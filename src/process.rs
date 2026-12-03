use crate::*;
use core::str;
use std::io::{Error, Result};
use std::process::ExitStatus;
use tokio::io::Take;
use tokio::process::{Child, ChildStdout};
use tokio::runtime::Handle;

/// A spawned media tool with its process group and stdio capture tasks.
pub(crate) struct DownloadProcess {
    /// Child handle; taken when the leader is reaped.
    child: Option<Child>,
    /// Process group id signalled by [`DownloadProcess::stop`] on Unix.
    #[cfg(unix)]
    group: i32,
    /// Whether the leader has been waited on.
    reaped: bool,
    /// Capture task for the bounded stderr tail.
    stderr: Option<JoinHandle<Vec<u8>>>,
    /// Capture task for the parsed stdout records.
    stdout: Option<JoinHandle<Vec<(PathBuf, String)>>>,
}

/// Classify yt-dlp stderr into a short failure label.
pub(crate) fn stderr_detail(text: &str) -> &'static str {
    // Precedence matters more than any single needle. A concrete transport,
    // format, size, or limit failure outranks yt-dlp's soft cookie hint,
    // because YouTube prints that hint on any rejected account session,
    // including downloads that actually died from a stalled CDN. The hint in
    // turn outranks a bare HTTP status: an invalid-session warning next to a
    // 403 is an expired jar, while a 403 without the warning is not.
    for (needle, label) in [
        (
            "Sign in to confirm you’re not a bot",
            "Authentication required",
        ),
        (
            "Sign in to confirm you're not a bot",
            "Authentication required",
        ),
        ("Sign in to confirm your age", "Age verification required"),
        ("age-restricted", "Age verification required"),
        ("Login required", "Authentication required"),
        ("does not pass filter", "Video filtered"),
        ("larger than max-filesize", "Size limit"),
        ("exceeds max-filesize", "Size limit"),
        ("Requested format is not available", "Format unavailable"),
        ("Requested format not available", "Format unavailable"),
        ("Read timed out", "Timeout"),
        ("read timed out", "Timeout"),
        ("timed out", "Timeout"),
        ("Connection reset by peer", "Network error"),
        ("Connection aborted", "Network error"),
        ("EOF occurred", "Network error"),
        ("Temporary failure in name resolution", "Network error"),
        ("HTTP Error 500", "HTTP 500"),
        ("HTTP Error 502", "HTTP 502"),
        ("HTTP Error 503", "HTTP 503"),
        ("HTTP Error 504", "HTTP 504"),
        ("HTTP Error 5", "HTTP 5xx"),
        ("cookies are no longer valid", "Cookies expired"),
        ("cookies have expired", "Cookies expired"),
        ("cookies are expired", "Cookies expired"),
        ("Cookies expired", "Cookies expired"),
        ("Fresh cookies", "Cookies expired"),
        ("HTTP Error 401", "Authentication required"),
        ("HTTP Error 403", "HTTP 403"),
        ("HTTP Error 404", "HTTP 404"),
        ("HTTP Error 429", "HTTP 429"),
        ("HTTP Error ", "HTTP error"),
        ("This video is private", "Private video"),
        (
            "Your IP address is blocked from accessing this post",
            "Site access restricted",
        ),
        (
            "This content isn't available to everyone",
            "Audience restricted",
        ),
        (
            "This video is available to this channel's members",
            "Members only",
        ),
        ("Join this channel", "Members only"),
        (
            "not made this video available in your country",
            "Region blocked",
        ),
        ("available in your country", "Region blocked"),
        ("This video is not available", "Video unavailable"),
        ("Video unavailable", "Video unavailable"),
        ("Unable to download video data", "Download interrupted"),
        ("The download is incomplete", "Download interrupted"),
        ("Postprocessing:", "Processing failed"),
        ("Conversion failed", "Processing failed"),
        ("ffmpeg not found", "Processing failed"),
        ("No space left on device", "Temporary storage limit"),
        ("Unsupported URL", "Unsupported URL"),
        ("Unable to extract", "Extractor failed"),
        ("Unable to download webpage", "Webpage unavailable"),
        ("Unable to download API page", "API unavailable"),
    ] {
        if text.contains(needle) {
            return label;
        }
    }
    "Download failed"
}

impl DownloadProcess {
    /// Wrap a spawned child and start capturing its stderr.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the child has no process id or it does not
    /// fit in an `i32`.
    pub(crate) fn new(mut child: Child) -> Result<Self> {
        #[cfg(unix)]
        let group = {
            let Some(pid) = child.id() else {
                tracing::warn!("spawned child has no process id");
                return Err(Error::other("spawned child has no process id"));
            };
            tracing::debug!(pid, "download process started");
            i32::try_from(pid)
                .map_err(|error| Error::other(format!("process id out of range: {error}")))?
        };
        let stderr = child.stderr.take().map(|mut pipe| {
            tokio::spawn(async move {
                let mut captured = Vec::new();
                let mut buffer = [0_u8; 1024];
                while let Ok(size) = pipe.read(&mut buffer).await {
                    if size == 0 {
                        break;
                    }
                    let keep = size.min(4096_usize.saturating_sub(captured.len()));
                    captured.extend_from_slice(buffer.get(..keep).unwrap_or_default());
                }
                captured
            })
        });
        Ok(Self {
            #[cfg(unix)]
            group,
            child: Some(child),
            reaped: false,
            stderr,
            stdout: None,
        })
    }

    /// Take the child's piped stdout, bounded to `limit` bytes.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when stdout was not piped.
    pub(crate) fn take_stdout(&mut self, limit: u64) -> Result<Take<ChildStdout>> {
        self.child
            .as_mut()
            .and_then(|child| child.stdout.take())
            .map(|pipe| pipe.take(limit))
            .ok_or_else(|| Error::other("spawned child has no piped stdout"))
    }

    /// Start the task that parses tab-separated stdout records.
    pub(crate) fn capture_stdout(&mut self) {
        self.stdout = self
            .child
            .as_mut()
            .and_then(|child| child.stdout.take())
            .map(|mut pipe| {
                tokio::spawn(async move {
                    const MAX_RECORD_BYTES: usize = 64 * 1024;
                    let mut records = Vec::new();
                    let mut line = Vec::new();
                    let mut overlong = false;
                    let mut buffer = [0_u8; 1024];
                    let finish_line =
                        |raw_line: &mut Vec<u8>, collected: &mut Vec<(PathBuf, String)>| {
                            if let Ok(text) = str::from_utf8(raw_line)
                                && let Some((raw_path, rest)) = text.split_once('\t')
                                && let Some((raw_title, raw_description)) = rest.split_once('\t')
                                && let (
                                    Ok(decoded_path),
                                    Ok(decoded_title),
                                    Ok(decoded_description),
                                ) = (
                                    serde_json::from_str::<String>(raw_path),
                                    serde_json::from_str::<String>(raw_title),
                                    serde_json::from_str::<String>(raw_description),
                                )
                                && let Some(body) =
                                    caption_text(Some(&decoded_title), Some(&decoded_description))
                            {
                                collected.push((PathBuf::from(decoded_path), body));
                            }
                            raw_line.clear();
                        };
                    while let Ok(size) = pipe.read(&mut buffer).await {
                        if size == 0 {
                            break;
                        }
                        let Some(chunk) = buffer.get(..size) else {
                            break;
                        };
                        for segment in chunk.split_inclusive(|byte| *byte == b'\n') {
                            let complete = segment.last() == Some(&b'\n');
                            let content = if complete {
                                segment.split_last().map_or(segment, |(_, head)| head)
                            } else {
                                segment
                            };
                            if records.len() < config().media.max_files && !overlong {
                                if line.len().saturating_add(content.len()) <= MAX_RECORD_BYTES {
                                    line.extend_from_slice(content);
                                } else {
                                    line.clear();
                                    overlong = true;
                                }
                            }
                            if complete {
                                if records.len() < config().media.max_files && !overlong {
                                    finish_line(&mut line, &mut records);
                                }
                                line.clear();
                                overlong = false;
                            }
                        }
                    }
                    if records.len() < config().media.max_files && !overlong && !line.is_empty() {
                        finish_line(&mut line, &mut records);
                    }
                    records
                })
            });
    }

    /// Collect the parsed stdout records within a one-second bound.
    pub(crate) async fn stdout_records(
        &mut self,
        deadline: time::Instant,
    ) -> Vec<(PathBuf, String)> {
        let Some(mut task) = self.stdout.take() else {
            return Vec::new();
        };
        let bound = time::Instant::now()
            .checked_add(Duration::from_secs(1))
            .unwrap_or(deadline);
        if let Ok(Ok(records)) = time::timeout_at(deadline.min(bound), &mut task).await {
            records
        } else {
            task.abort();
            Vec::new()
        }
    }

    /// Kill the child's process group unless the leader was already reaped.
    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "kills the whole process group so ffmpeg children do not outlive yt-dlp"
    )]
    pub(crate) fn stop(&self) {
        // A reaped leader no longer pins its PID/PGID; signalling it could hit another group.
        if self.reaped {
            return;
        }
        tracing::debug!("process stopped");
        let Some(target) = self.group.checked_neg() else {
            return;
        };
        // SAFETY: `target` is the negated process group id of the child we
        // spawned with `process_group(0)`, so the call signals that whole
        // group; `kill` has no other preconditions.
        let _status: i32 = unsafe { libc::kill(target, libc::SIGKILL) };
    }

    /// Kill the child unless the leader was already reaped.
    #[cfg(not(unix))]
    pub(crate) fn stop(&mut self) {
        if self.reaped {
            return;
        }
        tracing::debug!("process stopped");
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
    }

    /// Wait for the leader and record that it was reaped.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the child cannot be waited on or was already
    /// reaped.
    pub(crate) async fn wait(&mut self) -> Result<ExitStatus> {
        let started = time::Instant::now();
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| Error::other("child process already reaped"))?;
        let status = child.wait().await?;
        self.reaped = true;
        tracing::debug!(
            exit_code = status.code(),
            elapsed_ms = elapsed_ms(started),
            "process exited"
        );
        Ok(status)
    }

    /// Classify the captured stderr within a one-second bound.
    pub(crate) async fn stderr_label(&mut self, deadline: time::Instant) -> &'static str {
        let Some(mut task) = self.stderr.take() else {
            return "Download failed";
        };
        let bound = time::Instant::now()
            .checked_add(Duration::from_secs(1))
            .unwrap_or(deadline);
        let Ok(Ok(bytes)) = time::timeout_at(deadline.min(bound), &mut task).await else {
            task.abort();
            return "Download failed";
        };
        let text = str::from_utf8(&bytes).unwrap_or("");
        let label = stderr_detail(text);
        tracing::trace!(bytes = bytes.len(), "stderr captured");
        tracing::debug!(label, "stderr classified");
        label
    }
}

impl Drop for DownloadProcess {
    fn drop(&mut self) {
        if let Some(task) = self.stderr.take() {
            task.abort();
        }
        if let Some(task) = self.stdout.take() {
            task.abort();
        }
        if !self.reaped {
            self.stop();
            if let Some(mut child) = self.child.take()
                && let Ok(runtime) = Handle::try_current()
            {
                let _handle: JoinHandle<()> = runtime.spawn(async move {
                    drop(child.wait().await);
                });
                // Without a runtime, kill_on_drop still kills the leader.
            }
        }
    }
}
