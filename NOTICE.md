# Third-party code, trademarks and legal notes

This project is MIT licensed (see `LICENSE`). It includes or depends on the following; each keeps its own licence.

| Component | Where | Notes |
|---|---|---|
| cJSON | `drm/native/cJSON.*` | MIT, Dave Gamble and contributors |
| Vendored FairPlay wrapper | `drm/native/` | Forked from an MIT-licensed wrapper; the `zhaarey/wrapper` lineage it descends from declares no licence |
| libhybris loader | `drm/libhybris-core.so`, `drm/hybris-linker/q.so` | Prebuilt binaries; libhybris keeps its own licence (Apache 2.0 and others) |
| Cavern patch | `scripts/cavern-pipe.patch` | This project's changes to [VoidXH/Cavern](https://github.com/VoidXH/Cavern), with the Cavern lines they touch. The file is under Cavern's licence, not MIT: it may not be sold or carry advertising, and Cavern must be linked as its source. `scripts/install-cavern.sh` downloads Cavern and applies it |
| Rust crates | `Cargo.lock` | See each crate's licence; `deny.toml` lists what is allowed |

Apple's Android libraries are **not** included or redistributed. They are downloaded on the user's machine by
`scripts/fetch-fairplay-libs.sh`.

A Widevine device identity (private key and client ID) extracted from the Android emulator is built in
(`crates/streams/src/wv/embedded.rs`). It is not this project's to license, the MIT licence does not cover it, and it
may be revoked at any time.

## Trademarks

"Apple", "Apple Music", "FairPlay" and "Dolby Atmos" belong to their owners. "Widevine" belongs to Google LLC. This
project is not affiliated with, endorsed by or sponsored by any of them.

## Use

This software talks to Apple's services with your own account and subscription. Using it may break Apple's terms of
service, and working with DRM is restricted by law in some countries. You are responsible for how you use it. It is
not for sharing or redistributing music you have not the right to share.
