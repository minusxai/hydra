#!/usr/bin/env python3
"""Build the offline guides from the same Markdown that readers see on GitHub."""
import json
import os
import re
from html import escape
from html.parser import HTMLParser
from pathlib import Path
from string import Template
from urllib.parse import urlsplit

from markdown_it import MarkdownIt

ROOT = Path(__file__).resolve().parents[1]
os.chdir(ROOT)
OUT = Path("docs/docs")
SOURCE = Path("scripts/docs")
REPO = "https://github.com/minusxai/hydra"
BASE = "https://minusxai.github.io/hydra/"
GROUPS = {
    "Get started": [
        ("index", "Overview", "scripts/docs/overview.html"),
        ("runner", "Your first runner", "scripts/docs/runner.html"),
        ("concepts", "Core concepts", "docs/concepts.md"),
    ],
    "Run workloads": [
        ("fleet", "Local jobs and capacity", "README.md"),
        ("workflow", "Hydra workflow syntax", "SYNTAX.md"),
        ("integrations", "Integrations and services", "docs/integrations.md"),
        ("repositories", "Repository CI", "README.md"),
    ],
    "Operate": [
        ("install", "Install and add devices", "INSTALL.md"),
        ("network", "Private networks", "docs/network.md"),
        ("troubleshooting", "Troubleshooting", "docs/troubleshooting.md"),
        ("migration", "Upgrades and recovery", "MIGRATION.md"),
        ("security", "Security", "SECURITY.md"),
    ],
    "Understand Hydra": [
        ("architecture", "Architecture", "docs/architecture.md"),
        ("verification", "Test coverage", "docs/verification.md"),
        ("development", "Development and proofs", "README.md"),
        ("contributing", "Contributing", "CONTRIBUTING.md"),
        ("release", "Release process", "docs/release.md"),
    ],
}
PAGES = [item for group in GROUPS.values() for item in group]
FILES = {path: slug for slug, _, path in PAGES}
FILES["README.md"] = "index"
md = MarkdownIt("commonmark", {"html": False}).enable("table")


def slugify(label):
    return re.sub(r"[^\w -]", "", label.lower()).replace(" ", "-")


# Keep GitHub fragments stable when the README is split across task guides.
sections = {}
parts = {}
for chunk in re.split(r"(?m)(?=^## )", Path("README.md").read_text())[1:]:
    heading = chunk.splitlines()[0][3:]
    page = {
        "Install Hydra": "install",
        "Run your first GitHub Actions job": "runner",
        "Add a device or run a workflow": "index",
        "Start on one computer": "fleet",
        "What the numbers mean": "fleet",
        "GitHub options": "repositories",
        "Development": "development",
        "Optional persistent T3 host": "repositories",
        "Pinned CI profiles": "repositories",
        "Private repository checks": "repositories",
        "Scheduling": "development",
    }[heading]
    parts.setdefault(page, []).append(chunk)
    for title in re.findall(r"(?m)^##+ (.+)$", chunk):
        sections[slugify(title)] = page


def url(href, source):
    if href.startswith(BASE):
        suffix = href[len(BASE):]
        return "../" + (("index.html" + suffix) if not suffix or suffix.startswith("#") else suffix)
    ref = urlsplit(href)
    if ref.scheme:
        return href
    path = os.path.normpath(Path(source).parent / ref.path) if ref.path else source
    fragment = ref.fragment
    if path in FILES:
        page = FILES[path]
        if path == "INSTALL.md" and source == "README.md" and not fragment:
            fragment = "add-a-device"
        if path == "README.md" and fragment:
            page = sections[fragment]
            if page in ("runner", "index"):
                fragment = ""
        return page + ".html" + ("#" + fragment if fragment else "")
    if path in ("docs/install.sh", "docs/install.ps1", "docs/state-model.html"):
        return "../" + Path(path).name
    if not Path(path).exists():
        raise ValueError(f"{source} references missing {path}")
    kind = "tree" if Path(path).is_dir() else "blob"
    return f"{REPO}/{kind}/main/{path}" + ("#" + fragment if fragment else "")


def markdown(text, source):
    tokens = md.parse(text)
    for i, token in enumerate(tokens):
        if token.type == "heading_open":
            token.attrSet("id", slugify(tokens[i+1].content))
        for child in token.children or []:
            if child.type == "link_open":
                child.attrSet("href", url(child.attrGet("href"), source))
    return md.renderer.render(tokens, md.options, {})


def article(slug, path):
    if path.endswith(".html"):
        return Path(path).read_text()
    if path == "README.md":
        return markdown("".join(parts[slug]), path)
    content = Path(path).read_text().split("\n", 1)[1]
    if slug == "install":
        # The standalone introduction links back to the preceding install section.
        content = content.strip().split("\n\n", 1)[1]
        return (markdown(parts["install"][0], "README.md") +
                '<h2 id="add-a-device">Join an existing hub</h2>\n' + markdown(content, path))
    return markdown(content, path)


class Outline(HTMLParser):
    """Section names and text power both the page outline and offline search."""
    def __init__(self, title, body):
        super().__init__()
        self.items = [["", title, []]]
        self.heading = False
        self.variant = None
        self.platform_text = {}
        self.feed(body)

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "hidden" in attrs:
            platform = attrs.get("data-host") or attrs.get("data-os")
            if platform:
                self.variant = tag, platform
        if tag in ("h2", "h3", "h4"):
            self.items.append([attrs["id"], "", []])
            self.heading = True

    def handle_endtag(self, tag):
        if self.variant and tag == self.variant[0]:
            self.variant = None
        if tag in ("h2", "h3", "h4"):
            self.heading = False

    def handle_data(self, data):
        if self.variant:
            key = self.items[-1][0], self.variant[1]
            self.platform_text.setdefault(key, []).append(data)
        elif self.heading:
            self.items[-1][1] += data
        else:
            self.items[-1][2].append(data)


def sidebar(active):
    links = []
    for group, pages in GROUPS.items():
        links.append(f'<h2>{group}</h2>')
        for slug, title, _ in pages:
            current = ' aria-current="page"' if slug == active else ''
            links.append(f'<a href="{slug}.html"{current}>{title}</a>')
            if slug == "architecture":
                links.append('<a href="../state-model.html">Interactive state model ↗</a>')
    return "\n".join(links)


def adjacent(index, delta):
    pos = index + delta
    if not 0 <= pos < len(PAGES):
        return ""
    slug, title, _ = PAGES[pos]
    direction = "Previous" if delta < 0 else "Next"
    return f'<a rel="{"prev" if delta < 0 else "next"}" href="{slug}.html"><small>{direction}</small>{title}</a>'


def build():
    OUT.mkdir(exist_ok=True)
    template = Template((SOURCE / "layout.html").read_text())
    version = re.search(r"^version=([\d.]+)$", Path("docs/install.sh").read_text(), re.M)[1]
    search = []
    for i, (slug, title, path) in enumerate(PAGES):
        body = article(slug, path)
        page_title = "Hydra documentation" if slug == "index" else title
        toc = []
        outline = Outline(page_title, body)
        for ident, label, words in outline.items:
            href = f"{slug}.html" + ("#" + ident if ident else "")
            search.append([href, page_title, label, " ".join("".join(words).split())])
            if ident and f'<h2 id="{ident}"' in body:
                toc.append(f'<a href="#{ident}">{escape(label)}</a>')
        if slug == "runner":
            # Include commands constructed by runner.js and link to the matching selection.
            for key, text in {
                ("install", "win"): "Invoke-RestMethod install.ps1 Invoke-Expression",
                ("start", "win"): "New-Item -ItemType Directory -Force -Path Out-Null",
                ("register", "win"): "$env:Path",
                ("register", "windows"): "--os windows",
                ("workflow", "windows"): "shell: cmd ver",
                ("workflow", "macos"): "sw_vers uname -m",
            }.items():
                outline.platform_text.setdefault(key, []).append(" " + text)
            labels = {ident: label for ident, label, _ in outline.items}
            for (ident, platform), words in outline.platform_text.items():
                name = {"win": "Windows host", "windows": "Windows", "macos": "macOS"}[platform]
                query = "host=win" if platform == "win" else f"os={platform}"
                search.append([f"runner.html?{query}#{ident}", page_title,
                               f"{labels[ident]} · {name}", " ".join("".join(words).split())])
        section = next(group for group, pages in GROUPS.items() if PAGES[i] in pages)
        markup = template.substitute(
            slug=slug, title=page_title, group=section, repo=REPO, version=version,
            sidebar=sidebar(slug), toc="\n".join(toc), article=body, source=path,
            previous=adjacent(i, -1), following=adjacent(i, 1),
            runner='<script defer src="runner.js"></script>' if slug == "runner" else "",
        )
        (OUT / f"{slug}.html").write_text(markup)
    data = "[" + ",\n".join(json.dumps(row, ensure_ascii=False) for row in search) + "]"
    (OUT / "search-index.js").write_text("// Generated by scripts/update-docs.py\nconst guides = " + data + "\n")
    print(f"Built {len(PAGES)} guides and indexed {len(search)} sections")


if __name__ == "__main__":
    build()
