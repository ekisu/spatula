# Bundled UI assets

- `enchanted-wilds.jpg` is official Riot Games artwork used by the launcher hero.
  It was downloaded from Riot's public CMS and is bundled only for the launcher
  presentation. SHA-256:
  `282e856444c6836a6df7c1f327be83c52d5ff5dfa82b84211ae66d0227359af2`.
- `riot-games.svg` is the Riot Games mark used by the dedicated sign-in card.
- `NotoSans.ttf` and `NotoSerif.ttf` come from the Google Fonts Noto project.
  They are distributed under the SIL Open Font License in
  `NotoSerif-OFL.txt`.

Do not discover presentation artwork by scraping Riot web pages. Any future
remote artwork must come from trusted Spatula metadata that maps a channel and
set to an exact allowlisted Riot asset URL and expected SHA-256 digest. Bound,
verify, and cache downloads; replace cached content only after verification and
retain a neutral bundled fallback. Do not rehost or redistribute Riot artwork
without explicit permission.
