# Bundled UI assets

- `runeterra-fallback.jpg` is official Riot Games timeless Runeterra key art
  (*Lore & Legends*) used for the Signed Out screen and as the offline/uncached
  fallback hero background. When online and signed in, Spatula fetches the
  current official TFT seasonal hero banner from `cmsassets.rgpub.io` (bounded,
  strict HTTPS + host allowlist) and caches it atomically under
  `<data-root>/cache/seasonal-banner.jpg`.
- `spatula-mark.svg` and `riot-games.svg` are the reference vector marks rendered
  directly via Rune `Shape` paths.
- `PlusJakartaSans.ttf` is the Plus Jakarta Sans variable font bundled for all
  UI typography under the SIL Open Font License (`PlusJakartaSans-OFL.txt`).
