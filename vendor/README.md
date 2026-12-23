# Vendored crates

From [Grok Build](https://github.com/xai-org/grok-build), source revision `559751fdcec02d413e4c57c8832ab275e4f44980`,
Apache-2.0 (`LICENSE`). We own these copies; there is no plan to follow upstream.

| Directory | Upstream crate |
| --- | --- |
| `textarea` | `xai-ratatui-textarea` |
| `markdown` | `xai-grok-markdown` |
| `markdown-core` | `xai-grok-markdown-core` |

Changed: ported from ratatui 0.29 to 0.30 and crossterm 0.28 to 0.29, and
examples, benches, fuzz targets and playground binaries are removed.
