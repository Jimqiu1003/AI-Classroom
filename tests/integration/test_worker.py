import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
import wave

worker_path = Path(__file__).resolve().parents[2] / "workers/ai/worker.py"
spec = importlib.util.spec_from_file_location("worker",worker_path)
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class WorkerContract(unittest.TestCase):

    def test_soffice_uses_configured_path_then_path_and_system_folders(self):
        with tempfile.TemporaryDirectory(prefix="课堂 测试-") as directory:
            root = Path(directory)
            soffice = root / "LibreOffice" / "program" / "soffice.exe"
            soffice.parent.mkdir(parents=True)
            soffice.touch()
            with patch.dict(os.environ, {"ProgramW6432": str(root)}, clear=True):
                with patch.object(worker.shutil, "which", return_value=None):
                    self.assertEqual(worker.find_soffice(), str(soffice))
                with patch.object(worker.shutil, "which", return_value="soffice-on-path"):
                    self.assertEqual(worker.find_soffice(), "soffice-on-path")
            with patch.dict(os.environ, {"CLASSROOM_SOFFICE": str(soffice)}, clear=True):
                with patch.object(worker.shutil, "which", return_value=str(soffice)) as which:
                    self.assertEqual(worker.find_soffice(), str(soffice))
                    which.assert_called_once_with(str(soffice))
            with patch.dict(os.environ, {}, clear=True), patch.object(worker.shutil, "which", return_value=None):
                self.assertIsNone(worker.find_soffice())

    def test_installed_manifest_checks_equal_size_tampering_before_load(self):
        import hashlib
        import os

        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            weight = folder / "weight.bin"
            weight.write_bytes(b"good")
            (folder / ".classroom-model.json").write_text(json.dumps({"files": [{
                "path": weight.name, "bytes": 4, "sha256": hashlib.sha256(b"good").hexdigest(),
            }]}), encoding="utf-8")
            worker.verify_managed_model(folder)
            original = weight.stat()
            weight.write_bytes(b"evil")
            os.utime(weight, ns=(original.st_atime_ns, original.st_mtime_ns + 1_000_000_000))
            with self.assertRaisesRegex(ValueError, "清单不一致"):
                worker.verify_managed_model(folder)

    def test_weights_come_from_the_shared_store_the_request_names(self):
        """The desktop shares one model store across libraries; a request without
        the key still names the old in-library location."""
        self.assertEqual(worker.model_store({"root": "library", "models": "shared"}),
                         Path("shared"))
        self.assertEqual(worker.model_store({"root": "library"}), Path("library") / "models")

    def test_an_activated_version_resolves_inside_the_shared_store(self):
        with tempfile.TemporaryDirectory() as temp:
            models = Path(temp) / "models"
            (models / ".active").mkdir(parents=True)
            (models / ".active" / "faster-whisper-large-v3.json").write_text(
                json.dumps({"version": "2.0"}), encoding="utf-8")
            self.assertEqual(
                worker.model_folder(models, "faster-whisper-large-v3"),
                models / ".versions" / "faster-whisper-large-v3" / "2.0",
            )

    def test_starter_cpu_profile_uses_local_english_model_without_gpu(self):
        from types import SimpleNamespace
        word = SimpleNamespace(start=0.1, end=0.4, word="hello")
        segment = SimpleNamespace(start=0.1, end=0.4, text="hello", words=[word])
        model = Mock()
        model.transcribe.return_value = (iter([segment]), None)
        factory = Mock(return_value=model)
        with patch.dict(os.environ, {"CLASSROOM_ASR": "starter"}), \
                patch.dict("sys.modules", {"faster_whisper": SimpleNamespace(WhisperModel=factory)}), \
                patch.object(worker, "local_model", return_value="local-small-en") as local:
            result = worker.transcribe(Path("sample.wav"), Path("library"))
        local.assert_called_once_with(Path("library"), "faster-whisper-small.en")
        factory.assert_called_once_with(
            "local-small-en", device="cpu", compute_type="int8", local_files_only=True
        )
        model.transcribe.assert_called_once_with("sample.wav", language="en", word_timestamps=True)
        self.assertEqual(result[0]["words"], [[0.1, 0.4, "hello"]])

    def test_versioned_jsonl_worker_correlates_results_and_keeps_session_after_error(self):
        import contextlib
        import io

        requests = [
            {"type": "hello", "version": worker.IPC_VERSION},
            {"type": "request", "version": worker.IPC_VERSION, "id": "first", "request": {"stage": "test"}},
            {"type": "request", "version": worker.IPC_VERSION, "id": "second", "request": {"stage": "test"}},
        ]
        data = io.BytesIO("".join(json.dumps(frame) + "\n" for frame in requests).encode())
        replies = io.StringIO()
        with contextlib.redirect_stdout(replies), patch.object(worker, "run", side_effect=[ValueError("failed"), {"ok": True}]):
            worker.serve_jsonl(data)
        hello, error, result = [json.loads(line) for line in replies.getvalue().splitlines()]
        self.assertEqual(hello, {"type": "hello", "version": worker.IPC_VERSION,
                                 "worker_version": worker.WORKER_VERSION,
                                 "note_schema": worker.STUDY_NOTE_VERSION})
        self.assertEqual(error["id"], "first")
        self.assertEqual(error["type"], "error")
        self.assertEqual(result, {"id": "second", "version": worker.IPC_VERSION, "type": "result", "data": {"ok": True}})

    def test_jsonl_rejects_unsupported_handshake_and_unterminated_frame(self):
        import io
        # A version this worker does not speak is refused before any request.
        with self.assertRaisesRegex(ValueError, "handshake"):
            worker.serve_jsonl(io.BytesIO(b'{"type":"hello","version":1}\n'))
        # A frame that never gets its newline cannot be read whole.
        with self.assertRaisesRegex(ValueError, "incomplete"):
            frame = ('{"type":"hello","version":%d}' % worker.IPC_VERSION).encode()
            worker.serve_jsonl(io.BytesIO(frame))

    def test_qwen_reuses_verified_chunk_after_worker_interruption(self):
        from types import SimpleNamespace

        def window(sample, begin):
            return SimpleNamespace(tobytes=lambda: sample), begin, begin, begin + 60

        first = SimpleNamespace(text="first", time_stamps=[
            SimpleNamespace(start_time=0.2, end_time=0.4, text="first")])
        second = SimpleNamespace(text="second", time_stamps=[
            SimpleNamespace(start_time=0.2, end_time=0.5, text="second")])
        models = SimpleNamespace(Qwen3ASRModel=Mock())
        model = models.Qwen3ASRModel.from_pretrained.return_value
        windows = [window(b"first window", 0), window(b"second window", 60)]
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            models_path = path / "models"
            models_path.mkdir()
            with patch.dict(os.environ, {"CLASSROOM_ASR":"qwen"}), \
                    patch.dict("sys.modules", {"qwen_asr":models, "torch":SimpleNamespace(float16="float16")}), \
                    patch.object(worker, "local_model", return_value=str(models_path)), \
                    patch.object(worker, "audio_windows", return_value=windows):
                model.transcribe.side_effect = [[first], RuntimeError("worker stopped")]
                with self.assertRaisesRegex(RuntimeError, "worker stopped"):
                    worker.transcribe(Path("sample.wav"), path, path)
                self.assertEqual(len(list(path.glob("*.json"))), 1)

                model.transcribe.reset_mock()
                model.transcribe.side_effect = [[second]]
                rows = worker.transcribe(Path("sample.wav"), path, path)
                self.assertEqual(model.transcribe.call_count, 1)
                self.assertEqual([row["text"] for row in rows], ["first", "second"])
                self.assertGreater(rows[1]["start"], 60)

    def test_chunk_seal_rejects_tampering(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            payload = {"text":"original", "words":[[0.1,0.5,"original"]]}
            worker.write_chunk(path, "entry", payload)
            self.assertEqual(worker.read_chunk(path, "entry"), payload)
            data = json.loads((path/"entry.json").read_text())
            data["payload"]["words"][0][2] = "changed"
            (path/"entry.json").write_text(json.dumps(data))
            self.assertIsNone(worker.read_chunk(path, "entry"))

    def test_long_recording_keeps_last_sample_and_bounds_chunk_size(self):
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/"synthetic.wav"
            with wave.open(str(path),"wb") as out:
                out.setparams((1, 2, 16000, 0, "NONE", ""))
                for _ in range(90):
                    out.writeframes(bytes(60*16000*2))
            last=0
            count=0
            for samples,offset,begin,end in worker.audio_windows(path):
                self.assertEqual(begin,last)
                self.assertLessEqual(offset,begin)
                self.assertLessEqual(len(samples),62*16000)
                last=end
                count+=1
            self.assertGreater(count,1)
            self.assertEqual(last,5400)

    def test_invalid_note_reference_rejected(self):
        with patch.object(worker,"ollama",return_value={"items":[{"kind":"task","text":"Homework","source":9}]}):
            with self.assertRaisesRegex(ValueError,"来源"):
                worker.extract(["Read chapters one and two."],"English 11")

    def test_cleanup_rejects_lost_rows(self):
        request={"stage":"cleanup","asset":{"id":"a","path":"unused"},"root":".",
                 "lesson":{"results":{"a/asr":[{"text":"Do not submit."}]}}}
        with patch.object(worker,"ollama",return_value={"rows":[]}):
            with self.assertRaises(ValueError):
                worker.run(request)

    def test_visual_evidence_preserves_page_and_timestamp_association(self):
        import pymupdf
        with tempfile.TemporaryDirectory() as tmp:
            file=Path(tmp)/"sample.pdf"
            with pymupdf.open() as doc:
                doc.new_page().insert_text((70,70),"Chapter one")
                doc.new_page().insert_text((70,70),"Chapter two")
                doc.save(file)
            request={"stage":"vision","root":tmp,"asset":{"id":"asset","path":str(file)},"lesson":{"id":"sample"}}
            with patch.object(worker,"ollama",return_value="合成测试描述"):
                result=worker.run(request)
            self.assertEqual([p["page"] for p in result],[1,2])
            self.assertIn("Chapter two",result[1]["native"])
            self.assertTrue(Path(result[1]["preview"]).read_bytes().startswith(bytes.fromhex("89504e47")))

    def test_summary_uses_corrected_task_and_rejects_invented_sources(self):
        lesson={"assets":[{"id":"a","name":"test.wav"}],"course":"Math","results":{"a/notes":[{"kind":"task","text":"Do 1-5","source":0}]},
                "edits":{'a/note/["task",0,"Do 1-5"]':"Do 1-3"}}
        with patch.object(worker,"ollama",return_value={"items":[{"kind":"task","text":"作业","sources":["a/0"]}]}) as provider:
            self.assertEqual(worker.run({"stage":"summary","lesson":lesson})[0]["sources"],["a/0"])
            self.assertIn("Do 1-3",provider.call_args.args[0])
        with patch.object(worker,"ollama",return_value={"items":[{"kind":"task","text":"作业","sources":["wrong"]}]}):
            with self.assertRaises(ValueError):
                worker.run({"stage":"summary","lesson":lesson})

    def test_study_note_reduction_preserves_original_references(self):
        rows = [
            "Roll call. Turn off the hallway lights.",
            "Did you see last night's game?",
            "A derivative is the instantaneous rate of change.",
            "Student: can a derivative be zero even though the function changes elsewhere?",
            "Teacher: yes. Correction: at zero the derivative of x squared is zero.",
            "Example: the tangent to x squared at x=2 has slope 4.",
            "Submit questions 1–3 in the portal by Friday.",
            "Repeating: a derivative is the instantaneous rate of change.",
        ]
        candidates = [
            {"kind": "knowledge", "text": rows[2], "source": 2},
            {"kind": "mistake", "text": rows[3] + " " + rows[4], "source": 4},
            {"kind": "example", "text": rows[5], "source": 5},
            {"kind": "task", "text": rows[6], "source": 6},
        ]
        with patch.object(worker, "ollama", return_value={"items": candidates}) as provider:
            self.assertEqual(worker.extract(rows, "Math"), candidates)
            prompt = provider.call_args.args[0]
            for phrase in ("Skip unrelated side chat", "useful student", "teacher corrections", "by Friday"):
                self.assertIn(phrase, prompt)
        lesson = {"course": "Math", "assets": [{"id": "a", "name": "lesson.wav"}], "edits": {},
                  "results": {"a/notes": candidates + [candidates[0]] * 45}}
        first = [{"kind": note["kind"], "text": note["text"], "sources": [f"a/{i}"]}
                 for i, note in enumerate(candidates)]
        final = [dict(first[0], sources=["a/0", "a/48"]), *first[1:]]
        with patch.object(worker, "ollama", side_effect=[{"items": first}, {"items": final}]) as provider:
            output = worker.summarize_lesson(lesson)
            self.assertEqual(provider.call_count, 2)
            self.assertIn("整课最终笔记", provider.call_args.args[0])
            self.assertEqual([item["kind"] for item in output], ["knowledge", "mistake", "example", "task"])
            self.assertEqual(output[0]["sources"], ["a/0", "a/48"])
            self.assertTrue(all(item["schema_version"] == 2 for item in output))

    def test_local_tutor_never_enters_cloud_branch(self):
        with patch.object(worker,"ollama",return_value="test answer") as provider:
            self.assertEqual(worker.run({"stage":"tutor","cloud":False,"context":"small excerpt","question":"why?"}),"test answer")
            self.assertIn("small excerpt",provider.call_args.args[0])

    def test_vision_publishes_only_after_every_page_is_written(self):
        import pymupdf
        with tempfile.TemporaryDirectory() as tmp:
            file = Path(tmp) / "sample.pdf"
            with pymupdf.open() as doc:
                doc.new_page().insert_text((70, 70), "Chapter one")
                doc.new_page().insert_text((70, 70), "Chapter two")
                doc.save(file)
            request = {"stage": "vision", "root": tmp,
                       "asset": {"id": "asset", "path": str(file)}, "lesson": {"id": "sample"}}
            lesson_root = Path(tmp) / "derived/visual-analysis/sample"
            published = lesson_root / "asset"

            seen = {"calls": 0}

            def fail_on_second_page(prompt, image=None, structured=False):
                seen["calls"] += 1
                if seen["calls"] == 2:
                    raise RuntimeError("provider failed")
                return "description"

            with patch.object(worker, "language_model", side_effect=fail_on_second_page):
                with self.assertRaises(RuntimeError):
                    worker.run(request)
            self.assertFalse(published.exists(), "a failed run must not publish any page")
            self.assertEqual(list(lesson_root.iterdir()), [], "staging must not survive a failure")

            with patch.object(worker, "language_model", return_value="description"):
                result = worker.run(request)
            self.assertEqual([page["page"] for page in result], [1, 2])
            self.assertEqual(sorted(page.name for page in published.iterdir()), ["1.png", "2.png"])
            self.assertEqual(sorted(page.name for page in lesson_root.iterdir()), ["asset"])

    def test_vision_replaces_a_previous_page_set_without_mixing_versions(self):
        import pymupdf
        with tempfile.TemporaryDirectory() as tmp:
            file = Path(tmp) / "sample.pdf"
            with pymupdf.open() as doc:
                doc.new_page().insert_text((70, 70), "Chapter one")
                doc.new_page().insert_text((70, 70), "Chapter two")
                doc.save(file)
            request = {"stage": "vision", "root": tmp,
                       "asset": {"id": "asset", "path": str(file)}, "lesson": {"id": "sample"}}
            lesson_root = Path(tmp) / "derived/visual-analysis/sample"
            published = lesson_root / "asset"

            with patch.object(worker, "language_model", return_value="description"):
                worker.run(request)
            self.assertEqual(sorted(page.name for page in published.iterdir()), ["1.png", "2.png"])

            # The second revision has one page; the stale second page must not survive.
            file.unlink()
            with pymupdf.open() as doc:
                doc.new_page().insert_text((70, 70), "Chapter one only")
                doc.save(file)
            with patch.object(worker, "language_model", return_value="description"):
                result = worker.run(request)
            self.assertEqual([page["page"] for page in result], [1])
            self.assertEqual(sorted(page.name for page in published.iterdir()), ["1.png"])
            self.assertEqual(sorted(page.name for page in lesson_root.iterdir()), ["asset"])


if __name__=="__main__":
    unittest.main()
