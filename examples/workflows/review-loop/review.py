import json
import sys
from pathlib import Path

request = json.load(sys.stdin)
candidate = Path(request["inputs"]["candidate"]["path"]).read_text()
if candidate == "Draft 1":
    review = {
        "decision": "revise",
        "feedback": "Add the missing evidence.",
        "issues": [
            {"id": "evidence", "blocking": True, "message": "Cite the source evidence."}
        ],
    }
else:
    review = {"decision": "accept", "feedback": "Complete.", "issues": []}
print(json.dumps({"review": review}))
