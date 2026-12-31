"""Checks of the workflow files. Run from the repository root."""

import re
import unittest
from pathlib import Path


class WorkflowTests(unittest.TestCase):
    def test_no_comment_follows_an_anchor(self):
        """CodeQL stops reading a file at such a comment, but its check still succeeds."""
        found = [f"{path}: {match[0].split()[0]}" for path in sorted(Path(".github").rglob("*.yml"))
                 for match in re.finditer(r"(?<!\S)&[\w-]+\s+#", path.read_text(encoding="utf-8"))]
        self.assertEqual(found, [], "Move the comment into the step or above the key")


if __name__ == "__main__":
    unittest.main()
