# Third-Party Notices

Agent Operations Center is licensed under the Apache License, Version 2.0 (see [LICENSE](LICENSE)).

Third-party dependencies are not vendored in this repository; they are installed from `Cargo.lock` and `bun.lock` and retain their own licenses. All dependencies are permissive or file-level copyleft (MPL-2.0, used unmodified) and compatible with Apache-2.0.

The vast majority of dependencies are licensed under MIT, Apache-2.0, or dual-licensed with MIT/Apache-2.0 as an option. The dependencies whose licenses do not offer a pure MIT or Apache-2.0 option are listed below, verified against `Cargo.lock` and `bun.lock`.

## Rust (`Cargo.lock`)

| Crate(s) | License |
| --- | --- |
| `ring` | Apache-2.0 AND ISC |
| `webpki-roots` | CDLA-Permissive-2.0 |
| `unicode-ident` | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `icu_collections`, `icu_locale_core`, `icu_normalizer`, `icu_normalizer_data`, `icu_properties`, `icu_properties_data`, `icu_provider`, `litemap`, `potential_utf`, `tinystr`, `writeable`, `yoke`, `yoke-derive`, `zerofrom`, `zerofrom-derive`, `zerotrie`, `zerovec`, `zerovec-derive` | Unicode-3.0 |
| `curve25519-dalek`, `ed25519-dalek`, `subtle` | BSD-3-Clause |
| `libloading`, `rustls-webpki`, `untrusted` | ISC |
| `foldhash` | Zlib |

## JavaScript / TypeScript (`bun.lock`)

### Runtime (shipped in the server Docker image)

| Package(s) | License | Notes |
| --- | --- | --- |
| `web-push` | MPL-2.0 | Used unmodified as an npm dependency |
| `buffer-equal-constant-time` | BSD-3-Clause | |
| `inherits`, `minimalistic-assert` | ISC | |
| `postgres` | Unlicense | |

### Build / Development Only (not shipped in the runtime server image)

| Package(s) | License | Notes |
| --- | --- | --- |
| `lightningcss` (and platform-specific native packages) | MPL-2.0 | Used unmodified during dashboard CSS bundling |
| `caniuse-lite` | CC-BY-4.0 | Browser compatibility data used at build time |
| `graceful-fs` | BlueOak-1.0.0 | |
| `source-map`, `source-map-js` | BSD-3-Clause | |
| `electron-to-chromium`, `lru-cache`, `picocolors`, `semver`, `yallist` | ISC | |
