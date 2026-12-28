# 040: Python sandbox output artifacts, preinstalled libraries, and proactive prompt guidance

Date: 2026-12-28
Status: Accepted

## Context

`python` ([ADR 031](./031-python-sandbox.md)) runs stateless `python3 -I -B -` inside a disposable `runsc` container with only `numpy`, `pandas`, and `sympy` preinstalled and text-only `stdout`/`stderr` output. In practice this limits its usefulness in two ways:

1. **No file output:** the bot cannot generate charts, images, diagrams, QR codes, spreadsheets, or PDFs and attach them to its Telegram reply.
2. **Passive discovery:** `src/prompts/system.md` (`SYSTEM_PROMPT`) does not mention `python`, and the tool description emphasizes prohibitions, so the model rarely uses `python` proactively for calculations, data processing, or visual outputs unless explicitly told to.

Additionally, `docker-cache-prune.service` pruned `maksut-python-sandbox:v1` because disposable containers leave no running reference to the image; `packaging/python-sandbox.Dockerfile` now carries `LABEL keep=true` and host pruning excludes `label!=keep=true`.

## Decision

1. **Expand the pinned sandbox image (`packaging/python-sandbox.Dockerfile`).**
   - Keep the digest-pinned `python:3.12-slim-bookworm` base image and `LABEL keep=true`.
   - Install `fonts-dejavu-core` for Cyrillic rendering in `matplotlib` and `Pillow`.
   - Set `ENV HOME=/tmp MPLCONFIGDIR=/tmp/matplotlib MPLBACKEND=Agg` so libraries work cleanly under `--read-only` and `--user=65534:65534`.
   - Pin widely useful data, plotting, imaging, document, and parsing libraries: `numpy`, `pandas`, `sympy`, `scipy`, `matplotlib`, `pillow`, `qrcode`, `openpyxl`, `reportlab`, `pypdf`, `beautifulsoup4`, `lxml`, `pyyaml`, `tabulate`, `requests`.
   - Bake a read-only root-owned wrapper `/opt/maksut/runner.py` (`0444`) into the image and run `python3 -I -B /opt/maksut/runner.py` as `PYTHON_COMMAND`.

2. **Bounded `/tmp/out` artifact export without new host mounts.**
   - Preserve ADR 031's mount boundary: zero new host bind mounts into `runsc` and zero new volume mounts into `maksut` (`compose.yaml` unchanged). All generated files stay inside the existing 64 MiB `--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777`.
   - `/opt/maksut/runner.py` creates `/tmp/out`, executes user code in a child `python3 -I -B -` inheriting `stdin`/`stdout`/`stderr`, and on `exit_code == 0` scans `/tmp/out` non-recursively for regular non-symlink files (`O_NOFOLLOW`), sorted by name:
     - At most `3` files per call.
     - At most `4 MiB` per file and `6 MiB` total raw bytes per call.
     - Allowed extensions only: `png`, `jpg`, `jpeg`, `webp`, `gif`, `pdf`, `csv`, `txt`, `json`, `svg`, `xlsx`, `docx`, `zip`.
   - After the child exits, `runner.py` emits a single framed marker line on stdout carrying compact ASCII JSON (`ensure_ascii=True`, single-encoded so a 6 MiB raw total fits in ~8 MiB). `Capture` in `tools/python_sandbox_runtime.py` keeps user `stdout`/`stderr` strictly capped at `max_output_bytes` (32 KiB) and routes bytes after the marker into a separate bounded artifact buffer (`10 MiB` wire cap).
   - The supervisor validates every artifact entry (filename sanitization, extension allowlist, per-file and total byte caps, valid base64) and includes `"artifacts": [{"name": ..., "data_b64": ...}]` in the NDJSON response when non-empty.
   - Artifact bytes are untrusted data regardless of whether they came from `/tmp/out` or stdout framing; every security and format check runs on the supervisor and Rust sides.

3. **Reuse the existing `PreparedAttachment` delivery pipeline (`src/python_sandbox.rs`, `src/chat_tools.rs`).**
   - Raise `MAX_RESPONSE_LINE_BYTES` in `src/python_sandbox.rs` to `10 MiB` and deserialize responses directly into `#[serde(deny_unknown_fields)] struct WireResponse` with optional `artifacts` (preserving compatibility with 7-key responses).
   - In `python_tool_with`, decode and validate each artifact before writing a unique temp file into `config().paths.download_dir`:
     - Sanitize display filename (no path separators, control/bidi chars, max 80 chars) and enforce the allowed extension list and byte caps (`min(4 MiB, attachment_max_bytes, telegram.file_limit_bytes)`).
     - For image extensions (`png`, `jpg`, `jpeg`, `webp`), require `attachment_image::sniff_image` to recognize the image magic header and queue as `MediaKind::Photo`; reject mismatched non-image bytes instead of uploading them as a photo.
     - Queue all other allowed extensions as `MediaKind::Document` (never `MediaKind::Video` or `MediaKind::Audio`).
     - Enforce the per-turn cap `config().research.max_attachments` and push `ResearchAttachment { url: "python://artifact/<seq>/<name>", filename, prepared: Some(PreparedAttachment { ... }) }` into `state.research.attachments`.
   - Existing `ToolState::cleanup_prepared`, `attachment_send::send_interactive`, `scheduled_exec::deliver_attachments`, and `remove_temp` handle lifecycle, anchor revalidation, Telegram upload, and temp-file cleanup with no HTTP fetch.
   - Report queued artifact names and sizes in `format_for_model_with_artifacts` with the standard unconfirmed-delivery notice so the model does not claim delivery succeeded prematurely. Deploy the bot binary and host supervisor in lockstep so the additive `artifacts` response key is always accepted.
   - Increase default `wall_deadline_secs` in the supervisor from `10.0` to `20.0` (and client `request_timeout_secs` default from `15` to `25`) to give `matplotlib`/`scipy` cold starts under `runsc` reliable headroom.

4. **Proactive guidance in `SYSTEM_PROMPT` and `ToolSpec::description`.**
   - Add a `# Python Sandbox (\`python\`)` subsection to `src/prompts/system.md` (`ToolVisibility::All` only; no owner-only details) directing the model to proactively use `python` for math, data/API processing, code checks, and generating charts/images/files into `/tmp/out/<name>`.
   - Update `ToolKind::Python`'s description in `src/tool_registry.rs` to state the available packages, `/tmp/out/` export, and `DejaVu Sans` Cyrillic font path while keeping the host-isolation and untrusted-output rules intact.

## Alternatives

- **Per-call host bind mount at `/out`:** would introduce a writable host mount into `runsc`, require host-side permission/symlink/cleanup handling across `65534:65534` and `root`, and lack a per-call 64 MiB tmpfs cap unless a separate tmpfs were mounted per container.
- **`docker cp` after container exit:** does not read from `--tmpfs=/tmp` mounts because Docker's `cp` inspects only the container rootfs layer.
- **Persistent workspace across calls:** breaks ADR 031's single-use isolation invariant and reintroduces cross-turn state leakage.

## Consequences

- **Benefits:** Maksut can generate and send charts, images, QR codes, spreadsheets, and PDFs directly into interactive and scheduled chats without adding host mounts, containers, or delivery paths.
- **Costs:** Larger sandbox image (~350–450 MB vs ~180 MB) and higher `MAX_RESPONSE_LINE_BYTES` (10 MiB) on the local UDS; cold starts importing `matplotlib` take ~2–4 s under `runsc`.
- **Risks & mitigations:**
  - Spoofed image bytes → mitigated by `sniff_image` verification in Rust before `MediaKind::Photo`.
  - Temp-file leaks on aborted/PASS turns → mitigated by reusing `state.research.attachments` and `ToolState::cleanup_prepared`.
  - Prune deletion → mitigated by `LABEL keep=true` in `packaging/python-sandbox.Dockerfile` and `--filter "label!=keep=true"` in `~/nix/modules/docker.nix`.
