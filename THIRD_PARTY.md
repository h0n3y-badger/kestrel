# Third-party material

- `crates/kestrel-core/templates/gpt-oss.jinja`: the gpt-oss chat template from
  [openai/gpt-oss](https://huggingface.co/openai/gpt-oss-120b), Apache License
  2.0, as distributed in llama.cpp's `models/templates/openai-gpt-oss-120b.jinja`.
  Bundled unchanged; used only for gpt-oss GGUF files that carry no template.
- `crates/kestrel-core/tests/fixtures/*.html`: saved ollama.com search and tag
  pages, used only as parser test fixtures.
- `crates/kestrel-search/tests/fixtures/`: one saved results page each from
  DuckDuckGo Lite, Bing (scripts and styles stripped), the Wikipedia API and a
  Mojeek captcha page, used only as parser test fixtures.
- `crates/kestrel-search` is original code (no SearXNG or Omnisearch code). Its
  HTML parsing uses `scraper` (ISC) on `html5ever` (MIT/Apache-2.0) and
  `selectors`/`cssparser` (MPL-2.0, used unmodified as libraries).
- `patches/`: a patch against Ollama (MIT) for local use; see `patches/README.md`.

Kestrel runs, but does not include, [llama.cpp](https://github.com/ggml-org/llama.cpp)
(MIT) and optionally [Ollama](https://github.com/ollama/ollama) (MIT).
