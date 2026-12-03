# Unsafe FFI overlay

`Cargo.toml` sets `unsafe_code = "deny"` instead of the profile's `forbid`, for one
reviewed reason: the bot must kill a whole process group so that `ffmpeg` children do
not outlive `yt-dlp` when a download is cancelled or times out. Tokio exposes only
`Child::start_kill` (leader-only), and there is no safe standard-library call for
`kill(-pgid, SIGKILL)`.

Every unsafe site must be:

- covered by `#[expect(unsafe_code, reason = "...")]` on the narrowest item, never a
  module- or crate-level attribute;
- preceded by a `// SAFETY:` comment stating the invariant that makes the call sound
  (`undocumented_unsafe_blocks` is denied).

Current sites:

| Site | Why |
|---|---|
| `src/process.rs` (`kill_process_group`) | process-group SIGKILL; libc is the only API |
| `src/cookie_refresh_test.rs`, `src/web_config_test.rs` | `libc::geteuid()` to skip root-only test cases |

Adding another unsafe site requires updating this file in the same change and a
review of the invariant; the `#[expect]` fails the build if the unsafe block is
removed, so this list cannot rot silently.
