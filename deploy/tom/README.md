# Tom's patched Octo

Upstream release `2026.12.05` with Tom's fork patches:

- `getNowPlaying` also lists outside (YouTube) songs, from the last now-playing scrobble
  (`submission=false`) per listener and player. An entry goes when that player starts another
  song, or after 10 minutes (sooner once a known song length has run out). The family
  `own_now_playing` filter still applies. Code: `crates/octo/src/controllers/subsonic/now_playing.rs`.
- Outside song search uses the keyless iTunes Search API (`AppleCatalog`) as primary with
  `/lookup` thin-search padding and Deezer as fallback, preserving deterministic 22-char
  external IDs (`CatalogSource::Apple`). Last.fm is optional and off when `LASTFM_API_KEY`
  is blank.

The image is the upstream `2026.12.05` image (pinned by digest) with only `/app/octo` replaced.
The binary is a release asset of this fork, built with upstream's toolchain
(`cargo-chef rust-1.99-bookworm`, `--locked`). Keep `yt-dlp-shim` on
`ghcr.io/winters27/octo-yt-dlp-shim:2026.12.05` in lockstep.

Rollback: set Coolify `octo` back to `https://github.com/M4G1C14N5/octo.git#deploy-2026.11.15-tom.1:deploy/tom`
(or `ghcr.io/winters27/octo:2026.12.05`) and `yt-dlp-shim` back to its matching tag.
