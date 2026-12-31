"""Build the static, public docs corpus. Blog visibility stays with BlogController."""
import gzip
import json
import re
from html.parser import HTMLParser
from pathlib import Path

SITE = Path(__file__).resolve().parents[1]
VIEWS = SITE / "app/views"


def clean(text):
    return " ".join(text.split())


class Article(HTMLParser):
    def __init__(self):
        super().__init__()
        self.parts = []
        self.skip = None
        self.heading = None
        self.section = ""

    def handle_starttag(self, tag, attrs):
        if self.skip:
            return
        attrs = dict(attrs)
        if tag in ("style", "script", "svg", "nav", "template"):
            self.skip = tag
        elif tag == "section":
            self.section = attrs.get("id", "")
        elif tag in ("h2", "h3") or (tag == "a" and self.section and
                                      attrs.get("href") == "#" + self.section):
            self.heading = (tag, attrs.get("id", ""), self.section, [])
            self.section = ""
        elif tag in ("br", "p", "li", "tr", "td", "div", "pre"):
            self.handle_data(" ")

    def handle_data(self, data):
        if not self.skip:
            if self.heading:
                self.heading[3].append(data)
            else:
                self.parts.append(data)

    def handle_endtag(self, tag):
        if self.skip:
            if self.skip == tag:
                self.skip = None
        elif self.heading and tag == self.heading[0]:
            kind, anchor, section, pieces = self.heading
            self.parts.append((kind, anchor, section, clean("".join(pieces))))
            self.heading = None
        elif tag == "section":
            self.section = ""
        elif tag in ("p", "li", "td", "pre"):
            self.handle_data(" ")


def parts_for(view):
    html = VIEWS / (view + ".html.slv")
    if html.exists():
        source = html.read_text()
        source = re.sub(r'<%-\s*render_partial\("docs/getting-started/benchmarks_code"\)\s*%>',
                        lambda _: (VIEWS / "docs/getting-started/_benchmarks_code.html.slv").read_text(), source)
        article = Article()
        article.feed(re.sub(r"<%.*?%>", " ", source, flags=re.S))
        return article.parts

    parts = []
    fenced = False
    for line in (VIEWS / (view + ".md")).read_text().splitlines():
        if line.startswith("```"):
            fenced = not fenced
            continue
        if not fenced:
            line = re.sub(r"\[([^]]*)\]\([^)]+\)", r"\1", line).replace("`", "").replace("**", "")
            heading = re.match(r"^(##|###) (.*)", line)
            if heading:
                parts.append(("h" + str(len(heading[1])), "", "", heading[2]))
                continue
        parts.append(line + " ")
    return parts


def sections(path, page, parts):
    # Mirror buildOnThisPage in layouts/docs.html.slv for headings without ids.
    headings = [p for p in parts if isinstance(p, tuple) and p[0] != "a"]
    small = len(headings) <= 28 and sum(h[0] == "h2" for h in headings) <= 14
    seen = set()
    rows = {path: [path, page, page, []]}
    current = rows[path]
    for part in parts:
        if isinstance(part, str):
            current[3].append(part)
            continue
        tag, anchor, section, title = part
        if not title:
            continue
        if tag == "h2" or (small and tag == "h3"):
            if not anchor:
                base = re.sub("[^a-z0-9]+", "-", title.lower()).strip("-")[:60]
                anchor = base
                suffix = 1
                while anchor in seen:
                    suffix += 1
                    anchor = f"{base}-{suffix}"
            seen.add(anchor)
        # Changelog release ids route to the right page even after pagination.
        if path.endswith("/changelog"):
            anchor = section if tag == "h2" else ""
        else:
            anchor = section or anchor
        if anchor and re.fullmatch(r"[\w.:-]+", anchor):
            url = path + "#" + anchor
            current = rows.setdefault(url, [url, page, title, []])
        else:
            current[3].append(" " + title + " ")
    for url, page, title, text in rows.values():
        yield [url, page, title, clean("".join(text))]


def build():
    routes = (SITE / "config/routes.sl").read_text()
    controller = (SITE / "app/controllers/docs_controller.sl").read_text()
    actions = dict(re.findall(r"^def (\w+).*?\n(.*?)^end", controller, re.M | re.S))
    pages = {}
    for path, action in re.findall(r'get\("(/docs/[^"]+)", "docs#(\w+)"', routes):
        if path.startswith("/docs/blog") or path.endswith("/roadmap"):
            continue
        match = re.search(r'render_docs\(\s*"([^"]+)",\s*"([^"]+)"', actions.get(action, ""))
        if match:
            pages.setdefault(match[1], (path, match[2]))
    pages["docs/getting-started/changelog"] = ("/docs/getting-started/changelog", "Changelog")
    rows = [row for view, (path, page) in pages.items()
            for row in sections(path, page, parts_for(view))]
    if len(pages) < 150 or len(rows) < len(pages):
        raise ValueError("Incomplete docs corpus")
    payload = json.dumps(rows, ensure_ascii=False, separators=(",", ":")).encode()
    target = SITE / "public/js/search-sections.json.gz"
    target.write_bytes(gzip.compress(payload, mtime=0))
    print(f"{len(pages)} pages, {len(rows)} rows, {target.stat().st_size:,} bytes")


if __name__ == "__main__":
    build()
