import json
import sys
from pathlib import Path

request = json.load(sys.stdin)
assert Path(request["inputs"]["report"]["path"]).read_text() == "Draft 2"
print(json.dumps({"published": True}))
