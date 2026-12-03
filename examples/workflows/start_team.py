import json
import sys

json.load(sys.stdin)
print(json.dumps({"task": "Why is receipt-verified accepted-file handoff safer than passing mutable workspace filenames?"}))
