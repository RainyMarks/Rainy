"""内置文献检索的解析逻辑。不联网：替换掉 _get，喂固定的响应。"""
import json
import os
import sys
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from autosci import literature as L  # noqa: E402

ATOM = """<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>http://arxiv.org/abs/2406.16966v1</id>
    <published>2024-06-22T00:00:00Z</published>
    <title>Mitigating Noisy
      Supervision</title>
    <summary>  Noisy labels are
      ubiquitous.  </summary>
    <author><name>Yangdi Lu</name></author>
    <author><name>Wenbo He</name></author>
  </entry>
</feed>"""

OPENALEX = {"results": [{
    "title": "Robust Loss", "publication_year": 2023,
    "primary_location": {"source": {"display_name": "NeurIPS"}},
    "authorships": [{"author": {"display_name": "A. Author"}}],
    "abstract_inverted_index": {"labels": [1], "Noisy": [0], "hurt.": [2]},
    "cited_by_count": 12, "doi": "https://doi.org/10.1/x", "id": "https://openalex.org/W1"}]}

HTML = """<html><head><title>t</title><script>var x=1;</script></head><body>
<div class="banner">arXiv is now an independent nonprofit!</div>
<article class="ltx_document"><h1>A Paper</h1>
<p>We minimize <math alttext="\ell(x)"><mi>ℓ</mi><mo>(</mo></math> over data.</p>
<nav>skip me</nav></article><footer>site footer</footer></body></html>"""

BIB = """@article{vas17,
  title={Attention Is {All} You Need},
  year={2017}
}
@misc{fake,
  title = "Made Up Paper"
}
"""


class LiteratureTest(unittest.TestCase):
    def test_arxiv_atom(self):
        items = L.parse_arxiv_atom(ATOM)
        self.assertEqual(items[0]["title"], "Mitigating Noisy Supervision")
        self.assertEqual(items[0]["abstract"], "Noisy labels are ubiquitous.")
        self.assertEqual(items[0]["year"], 2024)
        self.assertEqual(items[0]["authors"], ["Yangdi Lu", "Wenbo He"])

    def test_openalex(self):
        with mock.patch.dict(os.environ, {"OPENALEX_API_KEY": ""}), \
                mock.patch.object(L, "_get", return_value=json.dumps(OPENALEX)) as g:
            items = L.search_openalex("noisy labels", limit=3, since=2021)
        self.assertEqual(items[0]["abstract"], "Noisy labels hurt.")
        self.assertEqual(items[0]["venue"], "NeurIPS")
        url = g.call_args.args[0]
        self.assertIn("from_publication_date%3A2021-01-01", url)
        self.assertNotIn("mailto", url)
        self.assertIsNone(g.call_args.kwargs.get("headers"))

    def test_openalex_key_from_env(self):
        with mock.patch.dict(os.environ, {"OPENALEX_API_KEY": "k123"}), \
                mock.patch.object(L, "_get", return_value=json.dumps(OPENALEX)) as g:
            L.search_openalex("q")
        self.assertEqual(g.call_args.kwargs["headers"], {"Authorization": "Bearer k123"})

    def test_search_text_survives_failures(self):
        def fake(url, **kw):
            if "openalex" in url:
                raise L.FetchError("api.openalex.org：HTTP 429", 429)
            return ATOM
        with mock.patch.dict(os.environ, {"OPENALEX_API_KEY": ""}), mock.patch.object(L, "_get", side_effect=fake):
            txt = L.search_text(["noisy labels"], limit=2)
        self.assertIn("检索失败", txt)
        self.assertIn("OPENALEX_API_KEY", txt)
        self.assertIn("Mitigating Noisy Supervision", txt)

    def test_html_to_text(self):
        t = L.html_to_text(HTML)
        self.assertIn("# A Paper", t)
        self.assertIn("$\ell(x)$", t)
        for junk in ("nonprofit", "var x", "skip me", "site footer", "ℓ"):
            self.assertNotIn(junk, t)

    def test_arxiv_id(self):
        self.assertEqual(L.arxiv_id("https://arxiv.org/abs/2609.19644v2"), "2609.19644v2")
        self.assertEqual(L.arxiv_id("2406.16966"), "2406.16966")
        self.assertEqual(L.arxiv_id("https://example.com/paper.pdf"), "")

    def test_verify_title(self):
        def src(titles=None, fail=False):
            def fn(title):
                if fail:
                    raise L.FetchError("x", 503)
                return titles or []
            return fn
        cases = {
            "ok": ((("A", src(fail=True)), ("B", src(["Attention is all you need."]))), "ok"),
            "mismatch": ((("A", src(["Attention is all we need for vision"])),), "mismatch"),
            "not_found": ((("A", src(["Something else entirely"])),), "not_found"),
            "error": ((("A", src(fail=True)), ("B", src(fail=True))), "error"),
        }
        for name, (sources, want) in cases.items():
            with self.subTest(name), mock.patch.object(L, "SOURCES", sources):
                self.assertEqual(L.verify_title("Attention Is All You Need")["status"], want)
        self.assertEqual(L.verify_title("{}")["status"], "no_title")

    def test_verify_bib(self):
        import tempfile
        bib = Path(tempfile.mkdtemp()) / "r.bib"
        bib.write_text(BIB, encoding="utf-8")
        with mock.patch.object(L, "SOURCES", (("A", lambda t: ["Attention Is All You Need"]),)):
            rep = L.verify_bib(bib)
        self.assertEqual([(r["key"], r["status"]) for r in rep], [("vas17", "ok"), ("fake", "not_found")])

    def test_user_agent_is_generic(self):
        self.assertRegex(L.USER_AGENT, r"^autosci/[\w.+-]+$")


if __name__ == "__main__":
    unittest.main()
