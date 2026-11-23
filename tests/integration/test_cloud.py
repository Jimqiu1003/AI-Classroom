import io
import json
import sys
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]/"workers/ai"))
import worker
import cloud_api


class CloudTests(unittest.TestCase):
    def test_cloud_cleanup_uses_selected_protocol_and_validates_json(self):
        for provider in cloud_api.ENDPOINTS:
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
        for provider in cloud_api.ENDPOINTS:
            body={"choices":[{"message":{"content":"answer"}}],"output":[{"content":[{"type":"output_text","text":"answer"}]}],"usage":{"total_tokens":12}}
            opener=Mock();opener.open.return_value=io.BytesIO(json.dumps(body).encode())
            with patch.object(cloud_api,"credential",return_value="test"),patch.object(cloud_api.urllib.request,"build_opener",return_value=opener):
                reply=cloud_api.complete({"provider":provider,"model":"test"},"describe",bytes.fromhex("89504e47"))
            self.assertIn("data:image/png;base64,",opener.open.call_args.args[0].data.decode())
            self.assertEqual(reply["answer"],"answer")
            self.assertEqual(reply["usage"]["total_tokens"],12)

    def test_unknown_provider_rejected_before_secret_access(self):
        with patch.object(cloud_api,"credential",side_effect=AssertionError):
            with self.assertRaises(ValueError):
                cloud_api.complete({"provider":"unknown","model":"m"},"test")

if __name__=="__main__":
    unittest.main()
