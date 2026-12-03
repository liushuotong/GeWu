"""Scoring is domain data: a negative score is still a successful script result."""

import json
import sys
from pathlib import Path

request = json.load(sys.stdin)
text = Path(request["inputs"]["report"]["path"]).read_text()
passed = any(line.startswith("Evidence:") for line in text.splitlines())
print(json.dumps({"passed": passed, "score": int(passed)}))
