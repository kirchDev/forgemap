"""A pull request must check every release line, and only a complete site goes online."""

import json
import operator
import re
import unittest
from pathlib import Path


def sources(event_name, base_ref=""):
    """Evaluate the matrix as GitHub does: the first value whose conditions hold."""
    workflow = Path(".github/workflows/site.yml").read_text(encoding="utf-8")
    expression = re.search(r"source: >-\s+\$\{\{ fromJSON\((.+?)\) \}\}", workflow, re.DOTALL)[1]
    context = {"github.event_name": event_name, "github.base_ref": base_ref}
    compare = {"==": operator.eq, "!=": operator.ne}
    for choice in expression.split("||"):
        *conditions, value = choice.split("&&")
        if all(compare[sign](context[name], other.strip("'")) for name, sign, other in map(str.split, conditions)):
            return json.loads(value.strip().strip("'"))


class ReleaseLines(unittest.TestCase):
    def test_a_pull_request_to_dev_builds_the_checkout_and_every_part(self):
        checkout, *lines = sources("pull_request", "dev")
        self.assertEqual(checkout, "checkout")
        self.assertGreater(len(lines), 1)
        self.assertEqual(lines, [f"releases {part}/{len(lines)}" for part in range(1, len(lines) + 1)])

    def test_every_other_pull_request_builds_the_checkout_and_the_whole(self):
        for base in "main", "another-branch":
            self.assertEqual(sources("pull_request", base), ["checkout", "releases"])

    def test_production_builds_the_whole(self):
        for event in "push", "workflow_dispatch":
            self.assertEqual(sources(event), ["releases"])


if __name__ == "__main__":
    unittest.main()
