import json
import sys
from pathlib import Path

request = json.load(sys.stdin)
loop = request["inputs"]["_loop"]
if loop["round"] > 1:
    assert loop["previous_review"]["feedback"] == "Add the missing evidence."
    assert Path(loop["previous_candidate"]["path"]).read_text() == "Draft 1"
Path("report.md").write_text(f"Draft {loop['round']}")
print("{}")
