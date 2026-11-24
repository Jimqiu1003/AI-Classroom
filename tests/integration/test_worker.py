import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import wave

worker_path = Path(__file__).resolve().parents[2] / "workers/ai/worker.py"
spec = importlib.util.spec_from_file_location("worker",worker_path)
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)


class WorkerContract(unittest.TestCase):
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

    def test_instruction_and_homework_remain_distinct_after_batch_retry(self):
        rows = ["Compare with your partner now.", "Submit question 2 tonight."]
        invalid = {"items": [{"kind": "task", "text": "Wrong range", "source": 4}]}
        valid = {"items": [
            {"kind": " instruction ", "text": rows[0], "source": "0"},
            {"kind": "task", "text": rows[1], "source": 1},
        ]}
        with patch.object(worker, "ollama", side_effect=[invalid, valid]) as provider:
            result = worker.extract(rows, "Math")
        self.assertEqual(provider.call_count, 2)
        self.assertEqual([(item["kind"], item["source"]) for item in result],
                         [("instruction", 0), ("task", 1)])

    def test_note_progress_logs_batches_without_classroom_text(self):
        lesson = {"id": "12345678-1234-1234-1234-123456789abc", "course": "Private class"}
        asset = {"id": "abcdefab-1234-1234-1234-123456789abc"}
        invalid = {"items": "invalid"}
        valid = {"items": [{"kind": "knowledge", "text": "Private answer", "source": 0}]}
        with tempfile.TemporaryDirectory() as tmp:
            with patch.object(worker, "ollama", side_effect=[invalid, valid]):
                notes = worker.extract_with_progress(["Private transcript"], lesson, asset, Path(tmp))
            self.assertEqual(notes, valid["items"])
            log, = (Path(tmp) / "logs").glob("*.jsonl")
            raw = log.read_text(encoding="utf-8")
            self.assertNotIn("Private", raw)
            events = [json.loads(line) for line in raw.splitlines()]
            self.assertEqual([e["event"] for e in events], ["start", "request", "retry", "batch_done", "done"])
            self.assertEqual([e["completed"] for e in events], [0, 0, 0, 1, 1])
            self.assertTrue(all(e["total"] == 1 for e in events))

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


if __name__=="__main__":
    unittest.main()
