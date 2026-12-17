<h1 align="center">Spatula</h1>

<p align="center">
  A Linux launcher for the standalone <strong>Teamfight Tactics</strong> client.<br>
  Play on Live or PBE. Spatula handles game updates, repairs and Wine setup.
</p>

<p align="center">
  <strong><a href="https://github.com/ekisu/spatula/releases/latest">Download AppImage</a></strong>
  &nbsp; · &nbsp; <a href="#nix">Nix</a>
  &nbsp; · &nbsp; <a href="docs/linux.md">Linux setup &amp; troubleshooting</a>
</p>

<p align="center">
  <img src="docs/images/spatula.webp" width="800" alt="Spatula showing Teamfight Tactics on Live (BR1), ready to play">
</p>

## Linux releases

**Linux x86-64**

Download the `Spatula-…-x86_64.AppImage` file from the [latest release](https://github.com/ekisu/spatula/releases/latest).
In your file manager, open **Properties → Permissions**, allow the file to run as a program, then double-click it.

Or open a terminal in the folder containing the downloaded AppImage:

```sh
chmod +x Spatula-*-x86_64.AppImage
./Spatula-*-x86_64.AppImage
```

[Trouble opening the AppImage?](docs/linux.md#appimage)

### Nix

With flakes enabled, run `nix run github:ekisu/spatula`. The Nix package includes the environment for Wine.

## First game

1. **Sign in with Riot.** Your account determines whether you play on Live or PBE and which region to use.
2. **Install.** Choose a folder on a Linux filesystem, confirm **Install** and wait for the download to finish.
3. **Play.** Spatula sets up Wine on the first launch, then opens TFT. You don’t need to install Wine yourself.

To change accounts, open your name in the top-right corner and select **Switch account**. This opens a fresh Riot sign-in; cancelling or failing keeps your current account active. **Log out** clears the saved sign-in on this computer and returns to the welcome screen. Your game files stay installed.

## FAQ

**Is Spatula an official Riot Games product?**

No. Spatula is an independent, community-developed project. It is not affiliated with, endorsed by, or supported by Riot Games.

**Is it safe to use my Riot account?**

Spatula is an unofficial third-party launcher that applies compatibility changes to run TFT on Linux. We cannot guarantee compliance with Riot’s policies or rule out account restrictions. Please review [Riot’s Terms of Service](https://www.riotgames.com/en/terms-of-service) and use Spatula at your own discretion.

**Will Spatula always work?**

Changes to the game, authentication services, or Riot’s policies may temporarily or permanently affect compatibility.

**How does authentication work?**

You sign in through Riot’s authentication page in an embedded browser. Spatula does not store your password. Session data is kept locally so you don’t have to sign in every time. **Switch account** starts a fresh sign-in and replaces the saved local session only when the new account succeeds; **Log out** removes the saved session from this computer.

## License

Spatula’s source code is available under the [MIT License](LICENSE). Third-party assets and dependencies retain their own licenses.

---

[Development](docs/development.md) · [Launcher behavior](docs/behavior.md) · [Wine and launch](docs/runtime-and-launch.md) · [Updater](docs/updater-internals.md)
