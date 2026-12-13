#!/usr/bin/env python3
"""Build the molds site into dist/: the homepage, the docs and news pages, install, and _headers.

The page source lives in src/index.html. The intro drops the five letters of
the hand-made wordmark one by one, so this script cuts assets/molds-wordmark.png
into per-letter alpha masks and inlines them where the source says __LETTERS__.
The nav shows the clay M from assets/molds-mark.png, inlined the same way where
the source says __MARK__, and the terminal demo recorded by record_demo.py
where it says __DEMO__. It also copies install.sh to dist/install and writes
Cloudflare Pages _headers so /install is served as plain text without caching.
docs_pages.py renders ../docs/ into dist/docs/ and ../CHANGELOG.md into
dist/news/ under the same clay M.
Requires Pillow and markdown.
"""

import base64
import io
import json
import shutil
from pathlib import Path

from PIL import Image, ImageOps

from docs_pages import build_docs_and_news_pages

HERE = Path(__file__).resolve().parent
WORDMARK = HERE.parent / "assets" / "molds-wordmark.png"
MARK = HERE.parent / "assets" / "molds-mark.png"
DEMO = HERE / "demo.json"


def clay_alpha(path, size):
    im = Image.open(path).convert("L")
    im.thumbnail((size, size))
    # Paper becomes transparent; the clay's grain survives as partial alpha.
    return ImageOps.invert(im).point(lambda v: 0 if v < 40 else min(255, (v - 40) * 255 // 170))


def png_uri(alpha):
    img = Image.new("LA", alpha.size, 0)
    img.putalpha(alpha)
    buf = io.BytesIO()
    img.save(buf, "PNG", optimize=True)
    return "data:image/png;base64," + base64.b64encode(buf.getvalue()).decode()


def mark():
    alpha = clay_alpha(MARK, 1254)
    alpha = alpha.crop(alpha.getbbox())
    alpha.thumbnail((128, 128))
    return png_uri(alpha)


def letters():
    alpha = clay_alpha(WORDMARK, 1600)
    top, bottom = alpha.getbbox()[1], alpha.getbbox()[3]
    inked = [any(alpha.getpixel((x, y)) > 60 for y in range(top, bottom, 2)) for x in range(alpha.width)]
    runs, start = [], None
    for x, on in enumerate(inked + [False]):
        if on and start is None:
            start = x
        elif not on and start is not None:
            if x - start > 20:
                runs.append((start, x))
            start = None
    assert len(runs) == 5, f"expected the five letters of molds, found {len(runs)}"
    out = {}
    for ch, (x0, x1) in zip("molds", runs):
        crop = alpha.crop((x0 - 4, top - 4, x1 + 4, bottom + 4))
        out[ch] = {"w": crop.width, "h": crop.height, "src": png_uri(crop)}
    return out


def main():
    page = (HERE / "src" / "index.html").read_text()
    assert page.count("__LETTERS__") == 1 and page.count("__MARK__") == 1 and page.count("__DEMO__") == 1
    dist = HERE / "dist"
    dist.mkdir(exist_ok=True)
    mark_uri = mark()
    page = page.replace("__LETTERS__", json.dumps(letters())).replace("__MARK__", mark_uri)
    page = page.replace("__DEMO__", DEMO.read_text().strip())
    (dist / "index.html").write_text(page)
    shutil.copyfile(HERE / "install.sh", dist / "install")
    (dist / "_headers").write_text(
        "/install\n"
        "  Content-Type: text/plain; charset=utf-8\n"
        "  Cache-Control: no-cache\n"
        "  X-Content-Type-Options: nosniff\n"
    )
    pages = build_docs_and_news_pages(dist, mark_uri)
    print(dist / "index.html")
    print(dist / "install")
    print(f"{dist / 'docs'}, {dist / 'news'}, {dist / '404.html'} ({len(pages)} pages)")


if __name__ == "__main__":
    main()
