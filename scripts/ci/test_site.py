"""A pull request must check every release line, and only a complete site goes online."""

import json
import re
import unittest
from pathlib import Path


class ReleaseLines(unittest.TestCase):
    def test_pull_requests_build_every_part_and_production_the_whole(self):
        workflow = Path(".github/workflows/site.yml").read_text(encoding="utf-8")
        pull_request, production = map(json.loads, re.findall(r"'(\[.+?\])'", workflow))
        parts = len(pull_request) - 1
        self.assertGreater(parts, 0)
        self.assertEqual(pull_request, ["checkout", *(f"releases {part}/{parts}" for part in range(1, parts + 1))])
        self.assertEqual(production, ["releases"])


if __name__ == "__main__":
    unittest.main()
