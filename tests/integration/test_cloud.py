import contextlib
import io
import json
import socket
import ssl
import sys
import tempfile
from pathlib import Path
import unittest
import urllib.error
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]/"workers/ai"))
import worker
import cloud_api


class DashScopeSample(unittest.TestCase):
    def test_user_bound_vault_never_stores_a_plaintext_key(self):
        if sys.platform != "win32":
            self.skipTest("Windows DPAPI")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "credentials" / "dashscope.dpapi"
            self.assertFalse(path.exists())
            self.assertEqual(cloud_api.dashscope_key(path, "synthetic-test-key"), "saved")
            self.assertNotIn(b"synthetic-test-key", path.read_bytes())
            self.assertEqual(cloud_api.dashscope_key(path), "synthetic-test-key")
            self.assertEqual(cloud_api.dashscope_key(path, "replacement-key"), "saved")
            self.assertEqual(cloud_api.dashscope_key(path), "replacement-key")
            path.write_bytes(b"corrupt encrypted credential")
            with self.assertRaises(ValueError):
                cloud_api.dashscope_key(path)

    def test_classroom_normalizes_words_and_anonymous_speakers(self):
        result = {"usage": {"duration": 3}, "transcript": {"transcripts": [{"sentences": [{
            "begin_time": 100, "end_time": 1300, "text": "Read chapter two.",
            "speaker_id": 3, "words": [{"begin_time": 100, "end_time": 300, "text": "Read"}],
        }]}]}}
        output = worker.classroom_transcript(result)
        self.assertEqual(output["rows"][0]["words"], [[0.1, 0.3, "Read"]])
        self.assertEqual(output["speakers"], [{"start": 0.1, "end": 1.3, "speaker": "SPEAKER_03"}])
        self.assertEqual(output["usage"], {"duration": 3})

    @patch.object(cloud_api, "classroom_connection", return_value={"region": "cn-beijing", "workspace": "ws-test", "key": "test"})
    @patch.object(cloud_api, "_upload_classroom_audio", return_value="oss://fixture/sample.wav")
    @patch.object(cloud_api, "dashscope_sample")
    def test_failed_task_query_does_not_make_classroom_upload_retryable(self, sample, upload, profile):
        sample.side_effect = [
            {"taskId": "known-id"},
            cloud_api.CloudFailure("network", cloud_api.PRE_SEND),
        ]
        with self.assertRaises(cloud_api.CloudFailure) as error:
            cloud_api.classroom_audio("fixture", {"model": "paraformer-v2"}, Path("fixture.wav"), "digest")
        self.assertEqual(error.exception.phase, cloud_api.AMBIGUOUS)
        self.assertIn("known-id", str(error.exception))
        upload.assert_called_once()
        self.assertEqual(sample.call_count, 2)

    def test_long_key_mask_keeps_the_ends_in_a_bounded_display(self):
        self.assertEqual(cloud_api.mask_key("sk-ws-AS" + "x" * 400 + "YU"),
                         "sk-ws-AS" + "*" * 18 + "YU")

    def test_multiple_connections_and_legacy_are_kept_encrypted_and_listed_masked(self):
        if sys.platform != "win32":
            self.skipTest("Windows DPAPI")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            legacy = "sk-ws-ASDFGHJKLZXCVBNMWERTYU"
            cloud_api.dashscope_key(root / "dashscope-cn-beijing.dpapi", legacy)
            keys = ["gsk-first-00123456789", "gsk-second-9876543210"]
            for index, key in enumerate(keys):
                item = cloud_api.speech_connection(root, {
                    "action": "add", "label": f"Account {index}", "provider": "Groq", "key": key,
                })
                self.assertEqual(item["maskedKey"], key[:8] + "*" * (len(key) - 10) + key[-2:])
                self.assertNotIn("key", item)
            listed = cloud_api.speech_connection(root, {"action": "list"})
            self.assertEqual(len({item["id"] for item in listed}), 3)
            self.assertEqual(listed[0]["maskedKey"], "sk-ws-AS" + "*" * (len(legacy) - 10) + "YU")
            for path in root.glob("*.dpapi"):
                for key in [legacy, *keys]:
                    self.assertNotIn(key.encode(), path.read_bytes())
            for item in listed[1:]:
                with patch.object(cloud_api, "_upload_speech_sample") as submit:
                    cloud_api.speech_connection(root, {"action": "sample", "id": item["id"],
                                                       "model": "whisper-large-v3-turbo"})
                    submit.assert_called_once_with("Groq", "whisper-large-v3-turbo",
                                                   keys[int(item["label"][-1])])

    @patch.object(cloud_api, "send")
    def test_each_upload_provider_uses_its_protocol_and_never_sends_key_to_sample_host(self, send):
        send.return_value = {"text": "Example"}
        opener = Mock()
        for provider, (url, models) in cloud_api.SPEECH_UPLOADS.items():
            opener.open.return_value = io.BytesIO(b"RIFF0000WAVEexample")
            with patch.object(cloud_api.urllib.request, "build_opener", return_value=opener):
                result = cloud_api._upload_speech_sample(provider, models[0], "synthetic-key")
            self.assertEqual(result["text"], "Example")
            opener.open.assert_called_with(cloud_api.DASHSCOPE_SAMPLE, timeout=15)
            name, endpoint, key, payload = send.call_args.args
            self.assertEqual((name, endpoint, key), (provider, url, "synthetic-key"))
            self.assertIn(b'name="file"; filename="sample.wav"', payload)
            self.assertEqual(b'name="model"' in payload, provider != "DeepSeek")

    @patch.object(cloud_api, "dashscope_key", return_value="synthetic-key")
    @patch.object(cloud_api, "send")
    def test_submits_only_the_public_sample_and_polls_without_resubmission(self, send, credential):
        send.side_effect = [
            {"output": {"task_id": "task-1"}},
            {"output": {"task_status": "RUNNING"}},
            {"output": {"task_status": "SUCCEEDED", "results": [{
                "subtask_status": "SUCCEEDED",
                "transcription_url": "https://result.oss-cn-beijing.aliyuncs.com/sample.json",
            }]}, "usage": {"total_tokens": 59}},
        ]
        parameters = ("unused.dpapi", "cn-beijing", "llm-fixture", "paraformer-v2")
        result = cloud_api.dashscope_sample(*parameters)
        self.assertEqual(result["taskId"], "task-1")
        submit = send.call_args
        self.assertTrue(submit.args[1].startswith("https://llm-fixture.cn-beijing.maas.aliyuncs.com/"))
        self.assertEqual(submit.kwargs["extra_headers"], {"X-DashScope-Async": "enable"})
        self.assertEqual(submit.args[3]["input"], {"file_urls": [cloud_api.DASHSCOPE_SAMPLE]})
        self.assertEqual(cloud_api.dashscope_sample(*parameters, "task-1")["status"], "RUNNING")
        opener = Mock()
        opener.open.return_value = io.BytesIO(b'{"transcripts":[{"text":"Example."}]}')
        with patch.object(cloud_api.urllib.request, "build_opener", return_value=opener):
            result = cloud_api.dashscope_sample(*parameters, "task-1")
        self.assertEqual(result["text"], "Example.")
        self.assertEqual(result["usage"], {"total_tokens": 59})
        opener.open.assert_called_once_with(
            "https://result.oss-cn-beijing.aliyuncs.com/sample.json", timeout=15
        )
        self.assertEqual([len(call.args) for call in send.call_args_list], [4, 3, 3])

    @patch.object(cloud_api, "dashscope_key")
    def test_rejects_untrusted_workspace_and_unsupported_model_before_reading_key(self, credential):
        with self.assertRaises(ValueError):
            cloud_api.dashscope_sample("unused", "cn-beijing", "foo.invalid/path", "paraformer-v2")
        with self.assertRaises(ValueError):
            cloud_api.dashscope_sample("unused", "ap-southeast-1", "llm-fixture", "paraformer-v2")
        credential.assert_not_called()


class InterruptedBody(io.BytesIO):
    """A status line arrived, then reading the body failed."""

    def read(self, *args):
        raise TimeoutError("read timed out")


class CloudFailureClassification(unittest.TestCase):
    """Where a request stopped is what decides whether it may ever be resent."""

    def send(self, *, raises=None, response=None):
        opener = Mock()
        if raises is not None:
            opener.open.side_effect = raises
        else:
            opener.open.return_value = response
        with patch.object(cloud_api.urllib.request, "build_opener", return_value=opener):
            return cloud_api.send("OpenAI", cloud_api.ENDPOINTS["OpenAI"], "synthetic")

    def failure(self, **kwargs):
        with self.assertRaises(cloud_api.CloudFailure) as caught:
            self.send(**kwargs)
        return caught.exception

    def test_a_request_that_never_left_is_safe_to_resend(self):
        for reason in (socket.gaierror(11001, "no such host"),
                       ConnectionRefusedError(10061, "refused"),
                       ssl.SSLCertVerificationError("certificate verify failed")):
            with self.subTest(reason=type(reason).__name__):
                failure = self.failure(raises=urllib.error.URLError(reason))
                self.assertEqual(failure.phase, cloud_api.PRE_SEND)
                self.assertIsNone(failure.http)
                self.assertTrue(failure.retryable)

    def test_a_timeout_cannot_prove_the_request_was_never_sent(self):
        # urllib merges a slow connect with a slow status line, so this is not
        # provably pre-send and must stay unresolved.
        failure = self.failure(raises=urllib.error.URLError(TimeoutError("timed out")))
        self.assertEqual(failure.phase, cloud_api.AMBIGUOUS)
        self.assertFalse(failure.retryable)

    def test_an_unknown_connection_failure_stays_unresolved(self):
        failure = self.failure(raises=urllib.error.URLError(ConnectionResetError("reset")))
        self.assertEqual(failure.phase, cloud_api.AMBIGUOUS)
        self.assertFalse(failure.retryable)

    def test_a_refusal_is_reported_with_its_status_code(self):
        for code in (400, 401, 403, 404, 422, 429):
            with self.subTest(code=code):
                failure = self.failure(
                    raises=urllib.error.HTTPError("https://x", code, "no", {}, None))
                self.assertEqual(failure.phase, cloud_api.RESPONSE)
                self.assertEqual(failure.http, code)
                self.assertFalse(failure.retryable)

    def test_a_server_error_may_have_inferred_before_it_failed(self):
        for code in (500, 502, 503, 504):
            with self.subTest(code=code):
                failure = self.failure(
                    raises=urllib.error.HTTPError("https://x", code, "no", {}, None))
                self.assertEqual(failure.phase, cloud_api.AMBIGUOUS)
                self.assertEqual(failure.http, code)
                self.assertFalse(failure.retryable)

    def test_a_redirect_is_a_refusal_because_no_body_is_processed(self):
        failure = self.failure(
            raises=urllib.error.HTTPError("https://x", 302, "found", {}, None))
        self.assertEqual(failure.phase, cloud_api.RESPONSE)
        self.assertFalse(failure.retryable)

    def test_a_body_that_never_finished_arriving_is_unresolved(self):
        failure = self.failure(response=InterruptedBody())
        self.assertEqual(failure.phase, cloud_api.RESPONSE_PARTIAL)
        self.assertFalse(failure.retryable)

    def test_an_unparsable_body_finished_and_is_already_paid_for(self):
        failure = self.failure(response=io.BytesIO(b"<html>not json</html>"))
        self.assertEqual(failure.phase, cloud_api.RESPONSE_COMPLETE)
        self.assertFalse(failure.retryable)

    def test_a_missing_key_never_touches_the_network(self):
        with patch.object(cloud_api, "credential",
                          side_effect=cloud_api.MissingCredential("请先在设置中保存 OpenAI API Key")):
            with self.assertRaises(cloud_api.CloudFailure) as caught:
                cloud_api.complete({"provider": "OpenAI", "model": "test"}, "probe")
        self.assertEqual(caught.exception.phase, cloud_api.PRE_SEND)
        self.assertTrue(caught.exception.retryable)

    def test_an_empty_answer_after_http_200_was_still_billed(self):
        body = {"choices": [{"message": {"content": ""}}]}
        opener = Mock()
        opener.open.return_value = io.BytesIO(json.dumps(body).encode())
        with patch.object(cloud_api, "credential", return_value="synthetic"), \
                patch.object(cloud_api.urllib.request, "build_opener", return_value=opener):
            with self.assertRaises(cloud_api.CloudFailure) as caught:
                cloud_api.complete({"provider": "DeepSeek", "model": "m"}, "probe")
        self.assertEqual(caught.exception.phase, cloud_api.RESPONSE_COMPLETE)
        self.assertFalse(caught.exception.retryable)

    def test_the_framing_survives_the_jsonl_boundary(self):
        requests = "".join(json.dumps(frame) + "\n" for frame in [
            {"type": "hello", "version": worker.IPC_VERSION},
            {"type": "request", "version": worker.IPC_VERSION, "id": "cloud",
             "request": {"stage": "tutor", "cloud": True, "context": "材料", "question": "为什么"}},
            {"type": "request", "version": worker.IPC_VERSION, "id": "local", "request": {"stage": "test"}},
        ])
        replies = io.StringIO()
        with patch.object(
                cloud_api, "credential",
                side_effect=cloud_api.MissingCredential("请先在设置中保存 API Key")), \
                contextlib.redirect_stdout(replies):
            worker.serve_jsonl(io.BytesIO(requests.encode()))
        hello, classified, unclear = [json.loads(line) for line in replies.getvalue().splitlines()]
        self.assertEqual(hello["type"], "hello")
        self.assertEqual(classified["id"], "cloud")
        self.assertEqual(classified["type"], "error")
        self.assertEqual(classified["phase"], cloud_api.PRE_SEND)
        self.assertNotIn("http", classified)
        # An exception that knows nothing about phases reports none, which the
        # desktop reads as unresolved rather than as a safe retry.
        self.assertEqual(unclear["id"], "local")
        self.assertNotIn("phase", unclear)


class CloudTests(unittest.TestCase):
    """Endpoint, protocol and payload shape for every supported provider."""

    def test_cloud_cleanup_uses_selected_protocol_and_validates_json(self):
        for provider in ("DeepSeek","OpenCode","OpenAI"):
            with self.subTest(provider=provider):
                reply=json.dumps({"rows":["Submit on Friday."]})
                body=({"choices":[{"message":{"content":reply}}]} if provider=="DeepSeek" else
                      {"output":[{"content":[{"type":"output_text","text":reply}]}]})
                opener=Mock()
                opener.open.return_value=io.BytesIO(json.dumps(body).encode())
                req={"stage":"cleanup","asset":{"id":"a","path":"unused"},"root":".",
                     "lesson":{"results":{"a/asr":[{"text":"submit on friday"}]}},
                     "route":{"provider":provider,"model":"test-model"}}
                with patch.object(worker,"ollama",side_effect=AssertionError("local LLM used")),patch.object(cloud_api,"credential",return_value="synthetic"),patch.object(cloud_api.urllib.request,"build_opener",return_value=opener):
                    self.assertEqual(worker.run(req),["Submit on Friday."])
                request=opener.open.call_args.args[0]
                self.assertEqual(request.full_url,cloud_api.ENDPOINTS[provider])
                self.assertEqual(request.get_header("Authorization"),"Bearer synthetic")
                self.assertEqual(json.loads(request.data)["model"],"test-model")
                self.assertIsNone(worker.route.get())

    def test_image_and_tutor_response(self):
        for provider in ("DeepSeek","OpenCode","OpenAI"):
            body={"choices":[{"message":{"content":"answer"}}],"output":[{"content":[{"type":"output_text","text":"answer"}]}],"usage":{"total_tokens":12}}
            opener=Mock();opener.open.return_value=io.BytesIO(json.dumps(body).encode())
            with patch.object(cloud_api,"credential",return_value="test"),patch.object(cloud_api.urllib.request,"build_opener",return_value=opener):
                reply=cloud_api.complete({"provider":provider,"model":"test"},"describe",bytes.fromhex("89504e47"))
            self.assertIn("data:image/png;base64,",opener.open.call_args.args[0].data.decode())
            self.assertEqual(reply["answer"],"answer")
            self.assertEqual(reply["usage"]["total_tokens"],12)

    def test_go_uses_go_endpoint_and_model_protocol(self):
        for model,path,reply in [
            ("opencode-go/deepseek-v4.1-flash","chat/completions",{"choices":[{"message":{"content":"ok"}}]}),
            ("gpt-6-luna","responses",{"output":[{"content":[{"type":"output_text","text":"ok"}]}]}),
        ]:
            config={"provider":"OpenCode Go","model":model,"session":"lesson-session","reuse_console":True}
            with patch.object(cloud_api,"credential",return_value="synthetic") as secret,patch.object(cloud_api,"send",return_value=reply) as send:
                self.assertEqual(cloud_api.complete(config,"probe")["answer"],"ok")
            self.assertEqual(send.call_args.args[1],cloud_api.ENDPOINTS["OpenCode Go"]+"/"+path)
            self.assertEqual(send.call_args.args[3]["model"],model.removeprefix("opencode-go/"))
            self.assertEqual(send.call_args.args[4],"lesson-session")
            secret.assert_called_once_with("OpenCode Go",reuse_console=True)

    def test_go_usage_does_not_send_inference(self):
        with patch.object(cloud_api,"credential",return_value="synthetic"),patch.object(cloud_api,"send",return_value={"usage":{"weekly":{"percent":25}}}) as send:
            self.assertEqual(cloud_api.go_usage(),{"weekly":{"percent":25}})
        self.assertEqual(send.call_args.args[1],"https://opencode.ai/inference/go/v1/usage")
        self.assertEqual(len(send.call_args.args),3)

    def test_unknown_provider_rejected_before_secret_access(self):
        with patch.object(cloud_api,"credential",side_effect=AssertionError):
            with self.assertRaises(cloud_api.CloudFailure) as caught:
                cloud_api.complete({"provider":"unknown","model":"m"},"test")
        # A local refusal must never be reported as a request that may have run.
        self.assertEqual(caught.exception.phase, cloud_api.PRE_SEND)
        self.assertTrue(caught.exception.retryable)

if __name__=="__main__":
    unittest.main()
