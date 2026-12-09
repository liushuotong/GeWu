"""Run the shipped example scripts without contacting an LLM/provider."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class ReportExample(unittest.TestCase):
    def run_script(self, name, request):
        output = subprocess.run(
            [sys.executable, str(HERE / name)],
            input=json.dumps(request), capture_output=True, text=True,
            check=True, timeout=5,
        )
        return json.loads(output.stdout)

    def test_missing_file_rejects_and_valid_negative_score_is_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            result = self.run_script("validate_report.py", {"work_dir": directory})
            self.assertFalse(result["valid"])
            self.assertTrue(result["violations"][0]["retryable"])
            report = Path(directory) / "report.md"
            report.write_text("# Report\nNo evidence yet.\n")
            self.assertEqual(
                self.run_script("validate_report.py", {"work_dir": directory}),
                {"valid": True, "violations": []},
            )
            request = {"inputs": {"report": {"path": str(report)}}}
            self.assertEqual(self.run_script("score_report.py", request), {"passed": False, "score": 0})
            report.write_text("# Report\nEvidence: accepted artifact receipt.\n")
            self.assertEqual(self.run_script("score_report.py", request), {"passed": True, "score": 1})


if __name__ == "__main__":
    unittest.main()
