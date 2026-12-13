# molds homepage

A static site hosted on Cloudflare Pages (`molds.dev`). `src/index.html` holds
the markup, CSS, and scripts; `install.sh` is the POSIX installer; `build.py`
cuts `../assets/molds-wordmark.png` into the intro's five letters, inlines the
terminal demo from `demo.json`, writes the self-contained page to
`dist/index.html`, copies `install.sh` to `dist/install`, and writes
`dist/_headers` so `/install` is served as plain text without caching.

`docs_pages.py` renders the documentation at `/docs/`: `../docs/README.md`
becomes `/docs/` and every page its topic list links becomes `/docs/<slug>/`,
in that order in the sidebar, styled by `src/docs.css`. The Markdown is
rendered as written; links between those docs become site URLs, and links to
other repository files point at GitHub. The build fails on a link to a doc the
README does not list or to a file that does not exist, so add a new guide to
`../docs/README.md`'s list to publish it. It renders `../CHANGELOG.md` at
`/news/` in the same frame, leaving out an empty `## Unreleased` section, and
fails on a `## ` heading other than `Unreleased` or `molds X.Y.Z — Mon D, YYYY`.
It also writes `404.html` in the same frame, so Cloudflare Pages answers an
unknown path with a 404 instead of the homepage.

```sh
python3 build.py          # needs Pillow and markdown
python3 -m http.server -d dist 8766
```

## Publish

The site deploys to Cloudflare Pages project `molds`, production branch `main`,
from the VPS using Cloudflare credentials through Relic:

```sh
cd homepage
npx wrangler pages deploy dist --project-name molds --branch main
```

Below the first screen, a terminal replays one mold's journey, one scene per
tab. `record_demo.py` produces `demo.json` by running every scene's
commands with the `molds` on PATH against a disposable PostgreSQL container, so
re-record (a `docker` command required; Podman works, see
`conformance/README.md`) whenever a command's output in the demo changes:

```sh
python3 record_demo.py
```
