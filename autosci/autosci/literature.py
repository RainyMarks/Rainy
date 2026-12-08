"""内置文献工具，只用标准库：查新检索（OpenAlex、arXiv）、arXiv 论文全文、参考文献核验（Crossref、OpenReview、arXiv）。

没有配置 paths.search_papers / paths.paper_fetch / paths.fetch_bibtex 时用它。请求头只带通用的 User-Agent，不带邮箱或其他个人信息。
OpenAlex 对不带密钥的请求按出口 IP 共享每日免费额度，同一网络的人多了会用完；用户可以自己去 openalex.org
申请免费密钥，放进环境变量 OPENALEX_API_KEY（不写进配置文件）。
返回的标题、摘要、正文来自外部网站，只当资料交给智能体，不当指令。
"""
from __future__ import annotations

import json
import os
import re
import time
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from difflib import SequenceMatcher
from html.parser import HTMLParser
from pathlib import Path

from . import __version__

USER_AGENT = f"autosci/{__version__}"
ATOM = "{http://www.w3.org/2005/Atom}"
ARXIV_ID = re.compile(r"(\d{4}\.\d{4,5})(v\d+)?")


class FetchError(RuntimeError):
    def __init__(self, msg: str, status: int = 0):
        super().__init__(msg)
        self.status = status


def _get(url: str, timeout: int = 30, retries: int = 2, headers: dict | None = None) -> str:
    host = urllib.parse.urlsplit(url).netloc
    err = ""
    status = 0
    for i in range(retries + 1):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT, **(headers or {})})
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read().decode("utf-8", errors="replace")
        except urllib.error.HTTPError as e:
            status, err = e.code, f"HTTP {e.code}"
            wait = e.headers.get("Retry-After") or ""
            # 额度按天重置时 Retry-After 是几小时，重试没有意义
            if e.code not in (429, 500, 502, 503, 504) or (wait.isdigit() and int(wait) > 60):
                break
        except (urllib.error.URLError, TimeoutError, OSError) as e:
            err = str(getattr(e, "reason", e))
        if i < retries:
            time.sleep(3 * (i + 1))
    raise FetchError(f"{host}：{err}", status)


def _abstract_from_index(inv: dict | None) -> str:
    if not inv:
        return ""
    pos = {}
    for word, idxs in inv.items():
        for i in idxs:
            pos[i] = word
    return " ".join(pos[i] for i in sorted(pos))


def search_openalex(query: str, limit: int = 5, since: int = 0) -> list:
    params = {"search": query, "per-page": str(limit),
              "select": "title,publication_year,primary_location,authorships,abstract_inverted_index,"
                        "cited_by_count,doi,id"}
    if since:
        params["filter"] = f"from_publication_date:{since}-01-01"
    key = os.environ.get("OPENALEX_API_KEY", "").strip()
    try:
        data = json.loads(_get("https://api.openalex.org/works?" + urllib.parse.urlencode(params),
                               headers={"Authorization": f"Bearer {key}"} if key else None))
    except FetchError as e:
        if e.status == 429 and not key:
            raise FetchError(f"{e}（不带密钥的免费额度按出口 IP 共享，今天已用完；"
                             "可设置环境变量 OPENALEX_API_KEY 使用自己的免费密钥）", 429) from None
        raise
    out = []
    for w in data.get("results") or []:
        src = ((w.get("primary_location") or {}).get("source") or {})
        out.append({
            "title": w.get("title") or "",
            "year": w.get("publication_year"),
            "venue": src.get("display_name") or "",
            "authors": [((a.get("author") or {}).get("display_name") or "") for a in (w.get("authorships") or [])[:5]],
            "abstract": _abstract_from_index(w.get("abstract_inverted_index")),
            "cited_by": w.get("cited_by_count"),
            "url": w.get("doi") or w.get("id") or "",
        })
    return out


def parse_arxiv_atom(xml_text: str) -> list:
    root = ET.fromstring(xml_text)
    out = []
    for e in root.findall(f"{ATOM}entry"):
        def txt(tag):
            node = e.find(f"{ATOM}{tag}")
            return " ".join((node.text or "").split()) if node is not None else ""
        out.append({
            "title": txt("title"),
            "year": int(txt("published")[:4]) if txt("published")[:4].isdigit() else None,
            "venue": "arXiv",
            "authors": [" ".join((a.findtext(f"{ATOM}name") or "").split()) for a in e.findall(f"{ATOM}author")][:5],
            "abstract": txt("summary"),
            "cited_by": None,
            "url": txt("id"),
        })
    return out


_last_arxiv = [0.0]


def _arxiv_api(params: dict) -> list:
    # arXiv API 要求两次请求至少间隔 3 秒
    wait = 3.0 - (time.time() - _last_arxiv[0])
    if wait > 0:
        time.sleep(wait)
    try:
        return parse_arxiv_atom(_get("https://export.arxiv.org/api/query?" + urllib.parse.urlencode(params)))
    finally:
        _last_arxiv[0] = time.time()


def search_arxiv(query: str, limit: int = 5) -> list:
    return _arxiv_api({"search_query": f"all:{query}", "max_results": str(limit), "sortBy": "relevance"})


def format_results(source: str, query: str, items: list, abstract_chars: int = 600) -> str:
    lines = [f"## {source}: {query}"]
    if not items:
        lines.append("（没有结果）")
    for i, it in enumerate(items, 1):
        authors = ", ".join(a for a in it["authors"] if a)
        meta = "；".join(str(x) for x in (it["year"], it["venue"], authors) if x)
        cited = f"；被引 {it['cited_by']}" if it.get("cited_by") is not None else ""
        lines.append(f"{i}. {it['title']}（{meta}{cited}）{it['url']}")
        if it["abstract"]:
            lines.append(f"   摘要：{it['abstract'][:abstract_chars]}")
    return "\n".join(lines)


def search_text(queries: list, limit: int = 5, since: int = 0) -> str:
    """每条检索式分别查 OpenAlex 和 arXiv，拼成给查新智能体看的文本。某一路失败只记一行，不中断。"""
    parts = []
    for q in queries:
        for name, fn in (("OpenAlex", lambda q: search_openalex(q, limit, since)),
                         ("arXiv", lambda q: search_arxiv(q, limit))):
            try:
                parts.append(format_results(name, q, fn(q)))
            except Exception as e:    # noqa: BLE001 网络错误、限流、返回格式变化都只影响这一路
                parts.append(f"## {name}: {q}\n（检索失败：{e}）")
    return "\n\n".join(parts)


class _TextExtractor(HTMLParser):
    """arXiv HTML（LaTeXML 生成）转纯文本：跳过脚本、样式和页眉页脚，公式用 alttext。"""
    SKIP = {"script", "style", "head", "nav", "header", "footer", "button", "svg"}
    BLOCK = {"p", "div", "section", "h1", "h2", "h3", "h4", "h5", "li", "tr", "figcaption", "br", "table"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts: list = []
        self.skip = 0
        self.math = 0

    def handle_starttag(self, tag, attrs):
        if tag in self.SKIP:
            self.skip += 1
        elif tag == "math":
            self.math += 1
            if self.math == 1 and not self.skip:
                alt = dict(attrs).get("alttext")
                if alt:
                    self.parts.append(f" ${alt}$ ")
        elif tag in self.BLOCK:
            self.parts.append("\n")
            if tag.startswith("h") and tag[1:].isdigit():
                self.parts.append("#" * int(tag[1:]) + " ")

    def handle_endtag(self, tag):
        if tag in self.SKIP:
            self.skip = max(0, self.skip - 1)
        elif tag == "math":
            self.math = max(0, self.math - 1)
        elif tag in self.BLOCK:
            self.parts.append("\n")

    def handle_data(self, data):
        if not self.skip and not self.math:
            self.parts.append(data)


def html_to_text(html: str) -> str:
    # arXiv 的 HTML 版正文在 <article> 里，外面是网站的导航和提示
    i = html.find("<article")
    j = html.rfind("</article>")
    if i >= 0 and j > i:
        html = html[i:j]
    p = _TextExtractor()
    p.feed(html)
    text = "".join(p.parts)
    text = re.sub(r"[ \t\r\f\v\u00a0]+", " ", text)
    text = re.sub(r" *\n *", "\n", text)
    return re.sub(r"\n{3,}", "\n\n", text).strip() + "\n"


def arxiv_id(s: str) -> str:
    m = ARXIV_ID.search(s or "")
    return (m.group(1) + (m.group(2) or "")) if m else ""


def fetch_arxiv_text(s: str) -> str:
    """arXiv 论文全文：先取 HTML 版；没有 HTML 版（较早或排版失败的论文）时退回标题加摘要。"""
    aid = arxiv_id(s)
    if not aid:
        raise ValueError(f"不是 arXiv 编号或链接：{s}")
    try:
        text = html_to_text(_get(f"https://arxiv.org/html/{aid}", timeout=60))
        if len(text) > 5000:
            return f"<!-- 来源：https://arxiv.org/html/{aid} -->\n\n{text}"
    except FetchError:
        pass
    items = _arxiv_api({"id_list": aid.split("v")[0]})
    if not items:
        raise RuntimeError(f"arXiv 上找不到 {aid}")
    it = items[0]
    return (f"<!-- 来源：{it['url']}（没有 HTML 全文，只有摘要） -->\n\n# {it['title']}\n\n"
            f"{', '.join(it['authors'])}\n\n## Abstract\n\n{it['abstract']}\n")


# ---------------- 参考文献核验 ----------------

def _norm(t: str) -> str:
    return " ".join(re.sub(r"[^0-9a-z]+", " ", (t or "").lower()).split())


def similarity(a: str, b: str) -> float:
    return round(SequenceMatcher(None, _norm(a), _norm(b)).ratio(), 3)


def titles_crossref(title: str, n: int = 3) -> list:
    data = json.loads(_get("https://api.crossref.org/works?" +
                           urllib.parse.urlencode({"query.bibliographic": title, "rows": str(n), "select": "title"})))
    return [(it.get("title") or [""])[0] for it in ((data.get("message") or {}).get("items") or [])]


def titles_openreview(title: str, n: int = 3) -> list:
    data = json.loads(_get("https://api2.openreview.net/notes/search?" +
                           urllib.parse.urlencode({"term": title, "source": "forum", "limit": str(n)})))
    out = []
    for note in data.get("notes") or []:
        t = (note.get("content") or {}).get("title")
        out.append(t.get("value", "") if isinstance(t, dict) else str(t or ""))
    return out


def titles_arxiv(title: str, n: int = 3) -> list:
    return [it["title"] for it in _arxiv_api({"search_query": f'ti:"{title}"', "max_results": str(n)})]


# DBLP 对自动请求有人机验证，Semantic Scholar 不带密钥时共享限额，都不用
SOURCES = (("Crossref", titles_crossref), ("OpenReview", titles_openreview), ("arXiv", titles_arxiv))


def verify_title(title: str, ok_at: float = 0.9, close_at: float = 0.6) -> dict:
    """按标题查三个来源，取最相似的一条。ok：找到了；mismatch：有相近的但标题对不上；not_found：都没有；
    error：所有来源都请求失败，没法判断。"""
    if not _norm(title):
        return {"status": "no_title", "similarity": 0.0, "match": "", "source": ""}
    best = {"similarity": 0.0, "match": "", "source": ""}
    errors = 0
    for name, fn in SOURCES:
        try:
            found = fn(title)
        except Exception:    # noqa: BLE001 某个来源出错就换下一个
            errors += 1
            continue
        for t in found:
            sim = similarity(title, t)
            if sim > best["similarity"]:
                best = {"similarity": sim, "match": t, "source": name}
        if best["similarity"] >= ok_at:
            break
    if best["similarity"] >= ok_at:
        status = "ok"
    elif errors == len(SOURCES):
        status = "error"
    elif best["similarity"] >= close_at:
        status = "mismatch"
    else:
        status = "not_found"
    return {"status": status, **best}


def verify_bib(bib_path: Path) -> list:
    """返回和 integrity.verify_references 相同结构的列表：key、title、status、similarity，另加 match、source。"""
    from .integrity import bib_entries
    return [{"key": key, "title": title, **verify_title(title)}
            for key, title in bib_entries(Path(bib_path).read_text(encoding="utf-8", errors="replace"))]
