"""A run that publishes the site ends green only if forgemap.dev has the manifest of that very build."""

import json
import re
import subprocess
import tempfile
import textwrap
import threading
import unittest
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

NEW, OLD = "62dbc763-dead-4ecb-8da8-92ca369a49e2", "0d3b0a52-7c1f-4c55-9a0e-5f7f3a1f2b10"
OLD_PAGE = "<html>old build v1</html>"
MANIFEST = "https://forgemap.dev/_nuxt/builds/latest.json"


def names(build, **other):
    """The file in which Nuxt names a build."""
    return json.dumps({"id": build, "timestamp": 1798690516520, **other})


@contextmanager
def site(*answers):
    """Serve the answers in turn, each a body or (status, body, headers). The last one stays."""
    left = list(answers)

    class Site(BaseHTTPRequestHandler):
        def do_GET(self):
            answer = left.pop(0) if len(left) > 1 else left[0]
            status, body, headers = (200, answer, {}) if isinstance(answer, str) else answer
            self.send_response(status)
            for name, value in headers.items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body.encode())

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Site) as server:
        threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()


def passes(published, *answers):
    """Run the step of the workflow after an upload of the published site, without its pauses."""
    workflow = Path(".github/workflows/site.yml").read_text(encoding="utf-8")
    step = workflow.partition("- name: Check the build manifest on forgemap.dev\n")[2]
    script = textwrap.dedent(re.search(r"\n +run: \|\n((?: {10}.*\n)+)", step)[1])
    with tempfile.TemporaryDirectory() as directory, site(*answers) as address:
        local = script.replace(MANIFEST, f"{address}/latest.json")
        assert re.findall(r"\w+://[\w.:]+", local) == [address], "No test may ask another server"
        path = Path(directory, ".output/public/_nuxt/builds/latest.json")
        path.parent.mkdir(parents=True)
        path.write_text(published, encoding="utf-8")
        return subprocess.run(["bash", "-e"], input="sleep() { :; }\n" + local, text=True, cwd=directory,
                              capture_output=True).returncode == 0


class ServedBuild(unittest.TestCase):
    def test_the_new_build_passes_at_once_or_after_a_moment(self):
        self.assertTrue(passes(names(NEW), names(NEW)))
        self.assertTrue(passes(names(NEW), OLD_PAGE, "", (503, names(NEW), {}), names(OLD), names(NEW)))

    def test_any_other_answer_fails(self):
        for answer in (names(OLD), OLD_PAGE, f"<html>{NEW}</html>", names(OLD, note=NEW), json.dumps(NEW),
                       names(NEW[:8]), names(NEW[:-1]), names(NEW + "0"), names(NEW + "\n"), names(""), "{}", ""):
            with self.subTest(answer):
                self.assertFalse(passes(names(NEW), answer))

    def test_only_one_json_object_counts(self):
        for other in "{}", names(OLD), names(NEW), "<html>":
            for answer in f"{other}\n{names(NEW)}", f"{names(NEW)}\n{other}":
                with self.subTest(answer):
                    self.assertFalse(passes(names(NEW), answer))

    def test_only_a_complete_answer_with_status_200_counts(self):
        with site(names(NEW)) as elsewhere:
            for answer in ((302, "", {"Location": elsewhere}), (302, names(NEW), {"Location": elsewhere}),
                           (302, names(NEW), {}), (203, names(NEW), {}), (404, names(NEW), {}), (503, names(NEW), {}),
                           (200, names(NEW), {"Content-Length": "999"})):
                with self.subTest(answer):
                    self.assertFalse(passes(names(NEW), answer))
        self.assertFalse(passes(names(NEW), (503, names(NEW), {}), ""), "The first answer is no longer valid")

    def test_a_site_without_a_valid_id_fails_whatever_is_online(self):
        for build in "", "1", "v1", NEW[:8], NEW[:-1], NEW + "0", NEW + "\n", NEW.upper(), f"build {NEW}", None, 1:
            for answer in names(build), names(NEW), OLD_PAGE:
                with self.subTest(build=build, answer=answer):
                    self.assertFalse(passes(names(build), answer))
        for published in "", "{}", OLD_PAGE:
            with self.subTest(published):
                self.assertFalse(passes(published, names(NEW)))


if __name__ == "__main__":
    unittest.main()
