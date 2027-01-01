# Licensing and commercial distribution

TerminalQ’s original code and the [six bot portraits](../apps/web/src/assets/avatars)
are licensed under [Apache 2.0](../LICENSE). You can sell the software, host it,
modify it and distribute binaries. Others can also redistribute and sell the
covered work. Apache 2.0 does not require publishing your changes. It includes
a limited contributor patent grant with a patent-litigation termination clause
and grants no general trademark rights.
See [sections 2–6](https://www.apache.org/licenses/LICENSE-2.0) and the
[Apache licensing FAQ](https://www.apache.org/foundation/license-faq.html).

Only rights in the original work are granted here. Third-party code, fonts,
data and content retain their own terms, including when embedded in generated
assets. Treat [design provenance](provenance/), archived mockups, screenshots
and other reference material as separate from the software grant. Keep them
out of product packages unless their rights have been checked separately.

## What ships

This review covers the locked default `terminalq-cli` build and production
browser bundle. It uses [Cargo.lock](../Cargo.lock), the
[npm lockfile](../apps/web/package-lock.json), package notices and the web
build. Counts describe the reviewed revision. A lockfile includes dependencies
that can be absent from a particular binary.

| Component | Finding | Distribution action |
| --- | --- | --- |
| Rust application | 329 external packages in the workspace lock. The normal dependency tree for `tq` on x86-64 GNU/Linux contains 192 external crates after excluding procedural macros. Across all targets it contains 222. | Preserve the selected licenses, attributions and disclaimers. Review the exact target, features and toolchain. |
| Axum, Tokio, SQLx, Serde and other libraries | Permissive licenses include MIT, Apache 2.0, BSD, ISC and zlib. The reviewed graph has no mandatory GPL or LGPL choice. | Under [Cargo license expressions](https://doc.rust-lang.org/cargo/reference/manifest.html#the-license-and-license-file-fields), choose a permitted branch of `OR` (including legacy `/`) and satisfy every part of `AND`. For example, choose Apache 2.0 for `r-efi` if included. Preserve origin and mark modified sources where required. |
| Workspace accounts | The locked [passkey-auth](https://github.com/marirs/passkey-auth-rs) 0.1.3 offers MIT or Apache 2.0. The account libraries `argon2`, `blake2`, `password-hash`, `rpassword`, `rtoolbox` and `windows-sys` 0.101.0 also offer Apache 2.0. | Select Apache 2.0 for `passkey-auth` and retain its `APACHE-LICENSE`. Its MIT file contains unfilled author and year fields. No Authelia server or Resend SDK is bundled. |
| AWS-LC, matchit and ICU | Some packages combine multiple licenses. | Carry the AWS-LC notices, both matchit and HTTPRouter notices and the [Unicode license](https://www.unicode.org/license.txt) for ICU code and data. |
| SQLite and platform roots | [SQLite itself is public domain](https://www.sqlite.org/copyright.html). Its Rust bindings have separate terms. Some targets include `webpki-root-certs`. | Keep the binding notices. Include [CDLA-Permissive-2.0](https://cdla.dev/permissive-2-0/) with that certificate data when distributed. |
| Browser code | React and React DOM 19.3.1, Scheduler 0.28.0, Marked 18.4.4 and emitted Vite and Rollup helpers carry MIT terms. [Marked](https://github.com/markedjs/marked/blob/master/LICENSE) also includes the original Markdown copyright and BSD conditions. | Supply [the browser notices](../apps/web/public/THIRD_PARTY_NOTICES.txt) with copies of the bundle. |
| Emoji graphics | 36 curated SVG graphics from [Twemoji (`jdecked/twemoji`)](https://github.com/jdecked/twemoji) in `apps/web/src/assets/emoji/` carry [CC-BY 4.0](https://creativecommons.org/licenses/by/4.0/) (unmodified). | Retain the CC-BY 4.0 attribution in [the browser notices](../apps/web/public/THIRD_PARTY_NOTICES.txt) (embedded into `/assets/app.js`). |
| Fonts | Ten webfonts across Archivo, Azeret Mono, Lato and Spectral use SIL OFL 1.1. | Keep the [copyrights and OFL](../apps/web/public/fonts/OFL.txt) with the [font files](../apps/web/public/fonts/LICENSES.md). Bundling in a paid product is allowed. Do not sell the fonts alone. Observe reserved names when modifying fonts, including Lato. See the [OFL FAQ](https://openfontlicense.org/ofl-faq/). |

Of 251 npm package entries, four are production dependencies. The other 247
are development entries. Build tools can emit code, as Vite and Rollup do.
Axe and its Playwright integration use [MPL 2.0](https://www.mozilla.org/en-US/MPL/2.0/FAQ/).
They run in testing. If you distribute them, check the covered source and
notice requirements. The `caniuse-lite` data uses
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), which requires
attribution and an indication of changes when shared. Contract validation
uses Python tooling resolved by uv. The development tools, CI actions, browser
executables and their environments are outside the application package.
Review their terms separately if you bundle them.

## Before distributing a build

1. Include [LICENSE](../LICENSE). Keep applicable copyright, patent, trademark
   and attribution notices. Clearly mark changed files. If an upstream work
   includes a NOTICE file, reproduce its relevant attributions as required by
   [section 4](https://www.apache.org/licenses/LICENSE-2.0).
2. After a locked native build, run `./scripts/collect-licenses` with uv, cached
   Cargo sources and the matching Rust documentation installed. It works
   offline and writes `dist/terminalq-licenses.zip`. Use the archive from
   a successful run for that build. It includes the license, browser and font
   notices, Rust library notices and an inventory of native runtime crates.
3. Review the archive against the files actually delivered. The collector
   searches package notice filenames and may include unused nested notices.
   It cannot identify every notice embedded in source, generated code or
   linked system libraries. Recheck dependencies and helpers after upgrades.
   Check cross-builds, non-default features, additional binaries, installers
   and container contents separately.
4. Give recipients the notices with the binary. The embedded server appends
   the Apache license, browser notices and font license to `/assets/app.js`
   in a comment. If you serve the web assets separately or strip comments,
   supply [LICENSE](../LICENSE), the browser notices and the OFL with them.

## Live data requires separate permission

The optional [Resend email service](account-access.md#configure-resend) uses
the provider’s HTTPS API. Review service terms and handling of recipient
data before enabling delivery for customers.

The [live tools](../crates/terminalq-api/src/bot_tools_live.rs) can contact
external providers. The code license gives no rights to their services or
results. Before enabling these features in a commercial offering, document
permission for the intended access, retention, display and redistribution.

- **Yahoo Finance** restricts automated collection under its
  [terms](https://legal.yahoo.com/us/en/yahoo/terms/otos/index.html) and
  [prohibits redistribution of finance data](https://help.yahoo.com/kb/account/SLN2310.html).
  Obtain appropriate rights or use a licensed market data feed.
- **FRED** has [commercial and series-specific conditions](https://fred.stlouisfed.org/legal/).
  Check attribution and prior permission for each series. The terms also
  restrict software and AI development or training uses.
- **SEC EDGAR** requires [fair access and requester identification](https://www.sec.gov/about/developer-resources).
  Check rights in filing content separately.
- Check the [DuckDuckGo terms](https://duckduckgo.com/terms),
  [Wikimedia API rules](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_API_Usage_Guidelines)
  and [content reuse terms](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use)
  for web search. Review fetched pages, model licenses and provider agreements
  for the specific deployment.

This inventory supports packaging review. Obtain legal advice for the actual
product and data agreements before launch. The [browser qualification
and visual review requirements](qualification-signoff.md) apply independently.
