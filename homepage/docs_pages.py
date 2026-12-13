"""Render molds' Markdown docs and changelog into the static pages served at molds.dev/docs/ and /news/.

docs/README.md is the index: it becomes /docs/, and every page its topic list
links (`- [Label](slug.md)`) becomes /docs/<slug>/, in that order in the sidebar.
CHANGELOG.md becomes /news/, the sidebar's last entry, without an empty
`## Unreleased` section; each `## molds X.Y.Z — Mon D, YYYY` heading is a dated
entry with its own anchor.
The Markdown is rendered verbatim with Python-Markdown; only links change:
links between docs and to the changelog point at their site URLs, and links to
other repository files point at GitHub. A link to a doc README.md does not
index, to a file that does not exist, or to a heading a page lacks fails the
build. src/docs.css styles every page.
Requires the `markdown` package.
"""

import html
import posixpath
import re
import shutil
from datetime import datetime
from pathlib import Path

import markdown

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
DOCS_SRC = ROOT / "docs"
CHANGELOG = ROOT / "CHANGELOG.md"
NEWS_PATH = "/news/"
DOCS_CSS = HERE / "src" / "docs.css"
GITHUB_REPO = "https://github.com/manuelschipper/molds"
GITHUB_BLOB = f"{GITHUB_REPO}/blob/main/"
FONTS = (
    "https://fonts.googleapis.com/css2?family=Sniglet:wght@400"
    "&family=Karla:wght@400;700&family=Spline+Sans+Mono:wght@400;600&display=swap"
)

# One topic line of docs/README.md: `- [Tutorial](tutorial.md) — ...`.
README_TOPIC = re.compile(r"^- \[([^]]+)\]\(([a-z0-9-]+)\.md\)", re.M)
HREF = re.compile(r'href="([^"]*)"')
ELEMENT_ID = re.compile(r'\sid="([^"]+)"')
# The start of each rendered `## ` section. Fenced code renders escaped inside
# <pre>, so a `## ` line in a code example never matches.
RENDERED_H2 = re.compile(r'(?=<h2 id=")')
# One rendered `## ` section: its opening tag, heading text, and everything after the heading.
RENDERED_SECTION = re.compile(r'(<h2 id="[^"]+">)(.*?)(<a class="anchor".*?</h2>)(.*)', re.S)
# A changelog release heading, `molds 0.4.2 — Dec 13, 2026`, split at its date.
RELEASE_HEADING_TEXT = re.compile(r"(molds \d+\.\d+\.\d+) — ([A-Z][a-z]{2} \d{1,2}, \d{4})")
HTML_COMMENT = re.compile(r"<!--.*?-->", re.S)


def read_docs_topics():
    """Returns the (label, slug) pairs docs/README.md lists, in its order."""
    topics = README_TOPIC.findall((DOCS_SRC / "README.md").read_text(encoding="utf-8"))
    assert topics, "docs/README.md lists no topics"
    for _, slug in topics:
        assert (DOCS_SRC / f"{slug}.md").is_file(), f"docs/README.md lists missing docs/{slug}.md"
    return topics


def github_heading_slugger():
    """Returns a heading slugify for one document that builds ids the way GitHub does.

    GitHub numbers a repeated heading `-1`, `-2`, ...; Python-Markdown's own
    suffix is `_1`, so the slugify numbers repeats itself and `doc.md#anchor`
    links agree on both sites.
    """
    seen = set()

    def github_heading_slug(value, separator):
        base = re.sub(r"[^\w\- ]", "", value.strip().lower()).replace(" ", separator)
        slug, repeat = base, 0
        while slug in seen:
            repeat += 1
            slug = f"{base}-{repeat}"
        seen.add(slug)
        return slug

    return github_heading_slug


def render_markdown(text):
    md = markdown.Markdown(
        extensions=["fenced_code", "tables", "toc"],
        extension_configs={"toc": {
            "slugify": github_heading_slugger(),
            "permalink": "#",
            "permalink_class": "anchor",
            "permalink_title": "Link to this section",
        }},
    )
    return md.convert(text)


def site_href(href, slugs, source_dir):
    """Maps one link in a doc to its address on the site.

    `source_dir` is the linking file's directory relative to the repository
    root ("docs" or "."). Links between indexed docs become /docs/<slug>/ URLs
    and links to CHANGELOG.md become /news/; links to any other repository file
    go to GitHub; absolute URLs and same-page anchors stay.
    """
    if not href or href.startswith(("#", "http://", "https://", "mailto:")):
        return href
    path, sep, fragment = href.partition("#")
    fragment = sep + fragment
    target = posixpath.normpath(posixpath.join(source_dir, path))
    if target == "CHANGELOG.md":
        return NEWS_PATH + fragment
    if target == "docs/README.md":
        return "/docs/" + fragment
    if target.startswith("docs/"):
        slug = target[len("docs/"):].removesuffix(".md")
        if slug not in slugs:
            raise SystemExit(f"Docs link to a page docs/README.md does not index: {href}")
        return f"/docs/{slug}/{fragment}"
    if target.startswith("..") or not (ROOT / target).exists():
        raise SystemExit(f"Docs link to a missing repository file: {href}")
    return GITHUB_BLOB + target + fragment


def doc_title_and_description(text):
    """Returns the doc's `# ` title and its first prose paragraph as plain text."""
    m = re.match(r"# (.+)\n", text)
    title = m.group(1).strip() if m else "molds docs"
    description = ""
    for block in text.split("\n\n")[1:]:
        block = block.strip()
        if block and not block.startswith(("#", "```", "-", "|", ">")):
            description = re.sub(r"\[([^]]+)\]\([^)]*\)", r"\1", block)
            description = re.sub(r"[`*_]", "", description).replace("\n", " ")
            break
    if len(description) > 160:
        description = description[:157] + "…"
    return re.sub(r"[`*_]", "", title), description


def topics_nav(entries, path):
    rows = []
    for href, label in entries:
        current = ' aria-current="page"' if href == path else ""
        rows.append(f'<a href="{href}"{current}>{html.escape(label)}</a>')
    return "\n      ".join(rows)


def site_nav_link(href, label, current):
    marker = ' aria-current="page"' if current else ""
    return f'<a href="{href}"{marker}>{label}</a>'


def docs_page(*, title, description, eyebrow, body, path, entries, current_label, style,
              section=None, indexable=True):
    """Returns one page in the docs frame; `section` ("docs", "news", or None) marks the top bar link."""
    nav = topics_nav(entries, path)
    title = html.escape(title)
    # The 404 page is served at every unknown path, so it names no canonical URL.
    indexing = (f'<link rel="canonical" href="https://molds.dev{path}">' if indexable
                else '<meta name="robots" content="noindex">')
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · molds</title>
<meta name="description" content="{html.escape(description)}">
{indexing}
<meta name="color-scheme" content="dark">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link rel="stylesheet" href="{html.escape(FONTS)}">
<style>
{style}
</style>
</head>
<body>
<div class="wrap">
  <header class="bar">
    <a class="bar-mark" href="/" aria-label="molds home"></a>
    <nav aria-label="Site">
      <a href="/#journey">demo</a>
      {site_nav_link("/docs/", "docs", section == "docs")}
      {site_nav_link(NEWS_PATH, "news", section == "news")}
      <a href="{GITHUB_REPO}">github</a>
    </nav>
  </header>
  <div class="layout">
    <aside class="side"><nav class="topics" aria-label="Docs">
      {nav}
    </nav></aside>
    <div class="col">
      <details class="topics-fold">
        <summary>Topics <b>{html.escape(current_label)}</b></summary>
        <nav class="topics" aria-label="Docs">
      {nav}
        </nav>
      </details>
      <p class="eyebrow">{html.escape(eyebrow)}</p>
      <main>
{body}
      </main>
      <footer class="foot">
        <a class="get" href="{GITHUB_REPO}#install">get started ↗</a>
        <a href="/docs/">docs</a>
        <a href="{NEWS_PATH}">news</a>
        <a href="{GITHUB_REPO}">github</a>
        <a href="{GITHUB_BLOB}LICENSE">MIT</a>
      </footer>
    </div>
  </div>
</div>
</body>
</html>
"""


def render_news_body(text):
    """Renders CHANGELOG.md for /news/: leaves out an empty Unreleased section and dates each release heading.

    Works on the rendered HTML, so `## ` lines inside fenced examples stay code.
    A release heading keeps its text as written; its date is wrapped in a <time>.
    A `## ` heading other than `Unreleased` or `molds X.Y.Z — Mon D, YYYY` fails the build.
    """
    intro, *sections = RENDERED_H2.split(render_markdown(text))
    kept = [intro]
    for section in sections:
        opening, heading, anchor, rest = RENDERED_SECTION.fullmatch(section).groups()
        if heading == "Unreleased":
            # Only comments or whitespace under it means nothing is unreleased yet.
            if HTML_COMMENT.sub("", rest).strip():
                kept.append(section)
            continue
        release = RELEASE_HEADING_TEXT.fullmatch(heading)
        if not release:
            raise SystemExit(f"CHANGELOG.md heading is not `molds X.Y.Z — Mon D, YYYY`: {heading}")
        version, date = release.groups()
        iso = datetime.strptime(date, "%b %d, %Y").date().isoformat()
        kept.append(f'{opening}{version} <span class="release-date">— '
                    f'<time datetime="{iso}">{date}</time></span>{anchor}{rest}')
    return "".join(kept)


def build_docs_and_news_pages(dist, mark_uri):
    """Writes the docs under dist/docs/, the changelog at dist/news/index.html, and dist/404.html; returns their paths."""
    topics = read_docs_topics()
    slugs = {slug for _, slug in topics}
    doc_entries = [("/docs/", "Index")] + [(f"/docs/{slug}/", label) for label, slug in topics]
    entries = doc_entries + [(NEWS_PATH, "News")]
    style = f":root{{--mark:url({mark_uri})}}\n" + DOCS_CSS.read_text(encoding="utf-8")

    # Generated output only: a doc dropped from the index must not stay served.
    for generated in ("docs", "news"):
        shutil.rmtree(dist / generated, ignore_errors=True)
    sources = {path: (DOCS_SRC / f"{source}.md").read_text(encoding="utf-8")
               for (path, _), source in zip(doc_entries, ["README"] + [slug for _, slug in topics])}
    sources[NEWS_PATH] = CHANGELOG.read_text(encoding="utf-8")
    source_dirs = {path: "." if path == NEWS_PATH else "docs" for path in sources}
    rendered = {path: render_news_body(text) if path == NEWS_PATH else render_markdown(text)
                for path, text in sources.items()}
    heading_ids = {path: set(ELEMENT_ID.findall(body)) for path, body in rendered.items()}

    def site_href_checked(href, page_path):
        mapped = site_href(href, slugs, source_dirs[page_path])
        target, sep, fragment = mapped.partition("#")
        target = target or page_path
        if sep and target in heading_ids and fragment not in heading_ids[target]:
            raise SystemExit(f"Docs link to a missing heading: {href} on {page_path}")
        return mapped

    written = []
    for path, label in entries:
        text = sources[path]
        title, description = doc_title_and_description(text)
        body = HREF.sub(
            lambda m: f'href="{html.escape(site_href_checked(html.unescape(m.group(1)), path))}"',
            rendered[path],
        )
        if path == NEWS_PATH:
            section, eyebrow = "news", "molds news"
            # The changelog opens straight into releases, so it has no prose to describe it.
            description = description or "What changed in each molds release, newest first."
        else:
            section, eyebrow = "docs", "molds docs" if path == "/docs/" else f"molds docs · {label}"
        out = dist / path.strip("/") / "index.html"
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(docs_page(
            title=title, description=description, eyebrow=eyebrow, body=body,
            path=path, entries=entries, current_label=label, style=style, section=section,
        ), encoding="utf-8")
        written.append(out)

    # A root 404.html makes Cloudflare Pages answer unknown paths with a 404
    # instead of its single-page-app fallback, which would serve the homepage.
    not_found = dist / "404.html"
    not_found.write_text(docs_page(
        title="Page not found", description="No page lives at this path.", eyebrow="404",
        body='<h1>Page not found</h1>\n<p>No page lives at this path. Try the '
             '<a href="/docs/">docs index</a> or the <a href="/">homepage</a>.</p>',
        path="/404", entries=entries, current_label="Index", style=style, indexable=False,
    ), encoding="utf-8")
    written.append(not_found)
    return written
