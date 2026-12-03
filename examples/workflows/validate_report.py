"""Delivery validation: reject with feedback, without publishing artifacts."""

import json
import sys
from pathlib import Path

request = json.load(sys.stdin)
report = Path(request["work_dir"]) / "report.md"
valid = report.is_file() and report.read_text().startswith("# Report")
violations = [] if valid else [{
    "code": "REPORT_HEADING",
    "path": "report.md",
    "message": "Create report.md beginning with '# Report'.",
    "retryable": True,
}]
print(json.dumps({"valid": valid, "violations": violations}))
