import json
import sys

request = json.load(sys.stdin)
review = request["candidate"]["results"]["review"]["outputs"]["text"]
violations = []
if len(review.strip()) < 40:
    violations.append("Write a substantive review, not a placeholder.")
for section in ["Assessment:", "Limitations:"]:
    if section not in review:
        violations.append(f"Missing section: {section}")
print(json.dumps({"valid": not violations, "violations": violations}))
