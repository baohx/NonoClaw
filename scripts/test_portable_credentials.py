import copy
import json
import runpy
import unittest
from pathlib import Path

prepare = runpy.run_path(str(Path(__file__).with_name("prepare-portable-settings.py")))
from portable_credentials import sanitize


class PortableCredentialsTest(unittest.TestCase):
    def test_nested_references_only(self):
        source = {
            "env": {"PROVIDER_KEY": "mock-secret"},
            "models": [{"apiKey": "$PROVIDER_KEY"}, {"apiKey": "mock-secret"}],
            "videoModels": [{"api_key": "mock-secret"}],
            "docModel": {"apiKey": "mock-doc", "apiSecret": "mock-ocr"},
            "providerBilling": {"providers": {"p": {"apiKey": "mock-secret"}}},
            "jev": {"apiKey": "mock-jev"},
            "elevenlabsApiKey": "mock-speech",
            "customHeaders": {"Authorization": "mock-token"},
            "maxTokens": 512,
        }
        before = copy.deepcopy(source)
        output = prepare["portable_settings"](source)
        self.assertEqual(source, before)
        self.assertNotIn("mock-", json.dumps(output))
        self.assertEqual(output["env"], {})
        self.assertEqual(output["maxTokens"], 512)
        self.assertEqual(output["models"], [{"apiKey": "$PROVIDER_KEY"}] * 2)
        self.assertEqual(output["docModel"]["apiSecret"], "$NONOCLAW_DOCMODEL_APISECRET")
        self.assertEqual(output, sanitize(output, {}))
        self.assertNotEqual(source, sanitize(source, {}))


if __name__ == "__main__":
    unittest.main()
