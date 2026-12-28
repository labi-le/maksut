import base64
import importlib
import importlib.util
import json
import os
import pathlib
import sys
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

runtime_module = importlib.import_module("python_sandbox_runtime")

RUNNER_PATH = TOOLS_DIR.parent / "packaging" / "python-sandbox-runner.py"
runner_spec = importlib.util.spec_from_file_location(
    "maksut_python_runner", RUNNER_PATH
)
runner_module = importlib.util.module_from_spec(runner_spec)
runner_spec.loader.exec_module(runner_module)

MIB = 1024 * 1024


def _b64(data: bytes) -> str:
    return base64.b64encode(data).decode("ascii")


def _wire(files: list[dict[str, str]]) -> bytes:
    return (
        json.dumps({"files": files}, ensure_ascii=True, separators=(",", ":")).encode(
            "ascii"
        )
        + b"\n"
    )


def _artifact_frame(files: list[dict[str, str]]) -> bytes:
    return b"\n" + runtime_module.ARTIFACT_MARKER + _wire(files)


class ParseArtifactsTests(unittest.TestCase):
    def test_valid_png_and_csv_are_accepted(self):
        files = [
            {"name": "plot.png", "data_b64": _b64(b"\x89PNG\r\n\x1a\n")},
            {"name": "data.csv", "data_b64": _b64(b"a,b\n1,2\n")},
        ]
        parsed = runtime_module.parse_artifacts(_wire(files))
        self.assertEqual(parsed, files)

    def test_all_allowed_extensions_and_case_insensitive(self):
        for extension in (
            "png",
            "jpg",
            "jpeg",
            "webp",
            "gif",
            "pdf",
            "csv",
            "txt",
            "json",
            "svg",
            "xlsx",
            "docx",
            "zip",
        ):
            parsed = runtime_module.parse_artifacts(
                _wire([{"name": f"file.{extension}", "data_b64": _b64(b"x")}])
            )
            self.assertEqual(len(parsed), 1, extension)
        upper = runtime_module.parse_artifacts(
            _wire([{"name": "PLOT.PNG", "data_b64": _b64(b"x")}])
        )
        self.assertEqual(upper[0]["name"], "PLOT.PNG")

    def test_more_than_three_files_rejected(self):
        files = [
            {"name": f"file{index}.txt", "data_b64": _b64(b"x")}
            for index in range(4)
        ]
        self.assertEqual(runtime_module.parse_artifacts(_wire(files)), [])

    def test_file_over_per_file_cap_rejected(self):
        files = [
            {
                "name": "big.png",
                "data_b64": _b64(b"\x00" * (4 * MIB + 1)),
            }
        ]
        self.assertEqual(runtime_module.parse_artifacts(_wire(files)), [])

    def test_total_cap_boundary_and_rejection(self):
        exact = [
            {"name": "a.zip", "data_b64": _b64(b"\x00" * (4 * MIB))},
            {"name": "b.zip", "data_b64": _b64(b"\x00" * (2 * MIB))},
        ]
        self.assertEqual(len(runtime_module.parse_artifacts(_wire(exact))), 2)
        over = [
            {"name": "a.zip", "data_b64": _b64(b"\x00" * (4 * MIB))},
            {"name": "b.zip", "data_b64": _b64(b"\x00" * (2 * MIB + 1))},
        ]
        self.assertEqual(runtime_module.parse_artifacts(_wire(over)), [])

    def test_disallowed_extensions_and_bad_names_rejected(self):
        bad_names = [
            "evil.exe",
            "noextension",
            "trailing.",
            "../evil.png",
            "dir/evil.png",
            "dir\\evil.png",
            "a..png",
            "ctrl\x00.png",
            "line\nbreak.png",
            "bidi\u202e.png",
            "iso\u2066.png",
            "",
            "a" * 77 + ".png",
        ]
        for name in bad_names:
            with self.subTest(name=name):
                raw = _wire([{"name": name, "data_b64": _b64(b"x")}])
                self.assertEqual(runtime_module.parse_artifacts(raw), [])
        longest_ok = "a" * 76 + ".png"
        self.assertEqual(len(longest_ok), 80)
        parsed = runtime_module.parse_artifacts(
            _wire([{"name": longest_ok, "data_b64": _b64(b"x")}])
        )
        self.assertEqual(parsed[0]["name"], longest_ok)

    def test_malformed_frames_rejected(self):
        for raw in (
            b"",
            b"   \n",
            b"not-json!!!",
            b"{not json",
            b"[]",
            b'{"files": "no"}',
            b'{"other": []}',
            b"[" * 2000 + b"]" * 2000,
            b"[" + b"{}," * 1000 + b"{}]",
            b'{"files":[' + b'{"name":"a.png","data_b64":""},' * 100 + b']}',
            _wire([{"name": "a.png"}]),
            _wire([{"name": "a.png", "data_b64": "***"}]),
            _wire(["not-an-object"]),
        ):
            with self.subTest(raw=raw[:40]):
                self.assertEqual(runtime_module.parse_artifacts(raw), [])
        with mock.patch.object(runtime_module.json, "loads") as loads:
            self.assertEqual(
                runtime_module.parse_artifacts(b"[" + b"{}," * 1000 + b"{}]"),
                [],
            )
            loads.assert_not_called()

    def test_response_frame_includes_artifacts_only_for_ok(self):
        artifacts = [{"name": "a.txt", "data_b64": _b64(b"x")}]
        ok = runtime_module.response_frame(
            "r1", "ok", 0, artifacts=artifacts
        )
        self.assertEqual(ok["artifacts"], artifacts)
        non_ok = runtime_module.response_frame(
            "r2", "nonzero_exit", 1, artifacts=artifacts
        )
        self.assertNotIn("artifacts", non_ok)
        empty = runtime_module.response_frame("r3", "ok", 0, artifacts=[])
        self.assertNotIn("artifacts", empty)
        omitted = runtime_module.response_frame("r4", "ok", 0)
        self.assertNotIn("artifacts", omitted)


class CaptureArtifactTests(unittest.TestCase):
    def test_user_stdout_and_marker_are_separated(self):
        capture = runtime_module.Capture(cap=1024)
        files = [{"name": "a.png", "data_b64": _b64(b"png")}]
        frame = _artifact_frame(files)
        payload = frame[1 + len(runtime_module.ARTIFACT_MARKER) :]
        capture.add(capture.buffer_out, b"hello\n")
        capture.add(capture.buffer_out, frame)
        out, err, limit = capture.snapshot()
        self.assertEqual(out, b"hello\n")
        self.assertEqual(err, b"")
        self.assertFalse(limit)
        self.assertEqual(capture.artifact_bytes(), payload)

    def test_leading_marker_at_stream_start_is_recognized(self):
        capture = runtime_module.Capture(cap=4)
        files = [{"name": "a.txt", "data_b64": _b64(b"x")}]
        payload = _wire(files)
        data = runtime_module.ARTIFACT_MARKER + payload
        capture.add(capture.buffer_out, data)
        out, _, limit = capture.snapshot()
        self.assertEqual(out, b"")
        self.assertFalse(limit)
        self.assertEqual(capture.artifact_bytes(), payload)

    def test_six_mib_raw_pair_fits_through_capture_and_parse(self):
        capture = runtime_module.Capture(cap=1024)
        files = [
            {"name": "a.zip", "data_b64": _b64(b"\x00" * (4 * MIB))},
            {"name": "b.zip", "data_b64": _b64(b"\x00" * (2 * MIB))},
        ]
        frame = runner_module.encode_frame(files)
        capture.add(capture.buffer_out, b"ok\n" + frame)
        raw = capture.artifact_bytes()
        self.assertIsNotNone(raw)
        parsed = runtime_module.parse_artifacts(raw)
        self.assertEqual(len(parsed), 2)

    def test_marker_split_across_chunks_and_pending_prefix(self):
        capture = runtime_module.Capture(cap=16)
        files = [{"name": "a.png", "data_b64": _b64(b"png")}]
        frame = _artifact_frame(files)
        payload = frame[1 + len(runtime_module.ARTIFACT_MARKER) :]
        capture.add(capture.buffer_out, b"abc")
        for offset in range(len(frame)):
            capture.add(capture.buffer_out, frame[offset : offset + 1])
        out, _, limit = capture.snapshot()
        self.assertEqual(out, b"abc")
        self.assertFalse(limit)
        self.assertEqual(capture.artifact_bytes(), payload)

    def test_limit_before_marker_still_triggers_output_limit(self):
        capture = runtime_module.Capture(cap=4)
        frame = _artifact_frame([{"name": "a.png", "data_b64": _b64(b"x")}])
        capture.add(capture.buffer_out, b"abcde" + frame)
        out, _, limit = capture.snapshot()
        self.assertTrue(limit)
        self.assertEqual(out, b"abcd")
        self.assertFalse(capture.artifact_bytes())

    def test_exact_cap_before_marker_is_not_limited(self):
        capture = runtime_module.Capture(cap=4)
        files = [{"name": "a.txt", "data_b64": _b64(b"x")}]
        payload = _wire(files)
        capture.add(capture.buffer_out, b"abcd")
        capture.add(
            capture.buffer_out,
            b"\n" + runtime_module.ARTIFACT_MARKER + payload,
        )
        out, _, limit = capture.snapshot()
        self.assertEqual(out, b"abcd")
        self.assertFalse(limit)

    def test_artifact_wire_overflow_is_ignored_without_limit(self):
        capture = runtime_module.Capture(cap=8)
        with mock.patch.object(runtime_module, "MAX_ARTIFACT_WIRE_BYTES", 32):
            capture.add(capture.buffer_out, b"ok\n")
            capture.add(
                capture.buffer_out,
                b"\n" + runtime_module.ARTIFACT_MARKER + b"A" * 64,
            )
            out, _, limit = capture.snapshot()
            self.assertEqual(out, b"ok\n")
            self.assertFalse(limit)
            self.assertIsNone(capture.artifact_bytes())

    def test_stderr_counts_against_cap_with_stdout(self):
        capture = runtime_module.Capture(cap=4)
        capture.add(capture.buffer_out, b"ab")
        capture.add(capture.buffer_err, b"cde")
        out, err, limit = capture.snapshot()
        self.assertTrue(limit)
        self.assertEqual(out, b"ab")
        self.assertEqual(err, b"cd")


class RunnerCollectionTests(unittest.TestCase):
    def _write(self, directory: pathlib.Path, name: str, data: bytes) -> None:
        (directory / name).write_bytes(data)

    def test_collects_sorted_allowed_files_and_skips_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            out = root / "out"
            out.mkdir()
            outside = root / "outside.png"
            outside.write_bytes(b"secret")
            self._write(out, "b.csv", b"1,2\n")
            self._write(out, "a.png", b"pngdata")
            self._write(out, "notes.exe", b"bad")
            self._write(out, "nested", b"")
            (out / "link.png").symlink_to(outside)
            (out / "subdir.png").mkdir()
            collected = runner_module.collect_artifacts(str(out))
            self.assertEqual(
                [item["name"] for item in collected], ["a.png", "b.csv"]
            )
            self.assertEqual(
                base64.b64decode(collected[0]["data_b64"]), b"pngdata"
            )
            self.assertEqual(
                base64.b64decode(collected[1]["data_b64"]), b"1,2\n"
            )

    def test_skips_invalid_filenames_and_rejects_symlinked_out_dir(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            out = root / "out"
            out.mkdir()
            self._write(out, "a" * 77 + ".png", b"too-long-name")
            self._write(out, " leading.png", b"ws")
            self._write(out, "good.png", b"ok")
            collected = runner_module.collect_artifacts(str(out))
            self.assertEqual([item["name"] for item in collected], ["good.png"])
            link = root / "out-link"
            link.symlink_to(out)
            self.assertEqual(runner_module.collect_artifacts(str(link)), [])

    def test_three_file_cap(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp)
            for index in range(4):
                self._write(out, f"f{index}.txt", b"x")
            collected = runner_module.collect_artifacts(str(out))
            self.assertEqual(
                [item["name"] for item in collected],
                ["f0.txt", "f1.txt", "f2.txt"],
            )

    def test_per_file_cap_skips_oversized_and_collects_smaller(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp)
            with open(out / "big.csv", "wb") as handle:
                handle.truncate(4 * MIB + 1)
            self._write(out, "small.csv", b"ok")
            collected = runner_module.collect_artifacts(str(out))
            self.assertEqual([item["name"] for item in collected], ["small.csv"])

    def test_total_cap_skips_overflow_and_keeps_later_small_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp)
            with open(out / "a.csv", "wb") as handle:
                handle.truncate(3 * MIB)
            with open(out / "b.csv", "wb") as handle:
                handle.truncate(3 * MIB + 1)
            self._write(out, "c.csv", b"z")
            collected = runner_module.collect_artifacts(str(out))
            self.assertEqual(
                [item["name"] for item in collected], ["a.csv", "c.csv"]
            )

    def test_frame_format_and_empty_frame(self):
        files = [{"name": "a.txt", "data_b64": _b64(b"hi")}]
        frame = runner_module.encode_frame(files)
        self.assertTrue(frame.startswith(b"\n__MAKSUT_ARTIFACTS_V1__:"))
        self.assertTrue(frame.endswith(b"\n"))
        encoded = frame.split(b":", 1)[1].strip()
        self.assertEqual(
            json.loads(encoded.decode("ascii")),
            {"files": files},
        )
        self.assertEqual(runner_module.encode_frame([]), b"")

    def test_main_child_exit_code_controls_artifacts(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = pathlib.Path(tmp)
            self.addCleanup(os.environ.pop, "MAKSUT_OUT_DIR", None)
            temp = out / "temp"
            temp.mkdir()
            self._write(temp, "x.png", b"png")
            with mock.patch.object(runner_module, "emit_artifacts") as emit, \
                mock.patch.object(
                    runner_module.subprocess,
                    "run",
                    return_value=SimpleNamespace(returncode=3),
                ) as run:
                self.assertEqual(runner_module.main(str(temp)), 3)
                run.assert_called_once_with(
                    ["python3", "-I", "-B", "-"], check=False
                )
                emit.assert_not_called()
            with mock.patch.object(runner_module, "emit_artifacts") as emit, \
                mock.patch.object(
                    runner_module.subprocess,
                    "run",
                    return_value=SimpleNamespace(returncode=0),
                ) as run:
                self.assertEqual(runner_module.main(str(temp)), 0)
                run.assert_called_once_with(
                    ["python3", "-I", "-B", "-"], check=False
                )
                emit.assert_called_once()
                files = emit.call_args.args[0]
                self.assertEqual([item["name"] for item in files], ["x.png"])
                self.assertEqual(os.environ["MAKSUT_OUT_DIR"], str(temp))


if __name__ == "__main__":
    unittest.main()
