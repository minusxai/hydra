"""Check static site navigation, including home, guides and state reference."""
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.ids = set()
        self.links = []
        self.feed(path.read_text())

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if key == "id":
                if value in self.ids:
                    raise ValueError(f"Duplicate id {value}")
                self.ids.add(value)
            if key == "src" or (key == "href" and tag != "link"):
                self.links.append(value)
        if tag == "link" and dict(attrs).get("rel") in {"icon", "stylesheet"}:
            self.links.append(dict(attrs)["href"])


root = Path("docs").resolve()
pages = {path: Page(path) for path in root.rglob("*.html")}
edges = {path: set() for path in pages}
total = 0
for path, page in pages.items():
    for href in page.links:
        ref = urlsplit(href)
        if ref.scheme in {"https", "mailto", "data"}:
            continue
        if ref.scheme or ref.netloc or ref.path.startswith("/"):
            raise ValueError(f"Non-portable link {href} in {path}")
        target = (path.parent / unquote(ref.path)).resolve() if ref.path else path
        if not target.is_relative_to(root) or not target.is_file():
            raise ValueError(f"Broken link {href} in {path}")
        if target in pages:
            edges[path].add(target)
            if ref.fragment and unquote(ref.fragment) not in pages[target].ids:
                raise ValueError(f"Missing section {href} in {path}")
        total += 1

visited = set()
pending = {root / "index.html"}
while pending:
    page = pending.pop()
    visited.add(page)
    pending.update(edges[page] - visited)
if visited != pages.keys():
    raise ValueError(f"Unreachable pages: {pages.keys() - visited}")
print(f"Verified {total} local references across {len(pages)} reachable pages")
