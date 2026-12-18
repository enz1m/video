# Video

A native video player and media-server client built with
[enzUI](https://github.com/enz1m/enzui). Watch local videos and network streams,
or browse Plex, Jellyfin and Emby libraries.

[Video on enzim.dev](https://enzim.dev/apps/video)

<p align="center">
  <a href="docs/screenshots/dark-knight.png"><img src="docs/screenshots/dark-knight.png" width="780" alt="The Dark Knight movie details in dark mode, with backdrop, poster, and related titles"></a>
  <br><sub>The Dark Knight · Plex movie details in dark mode</sub>
</p>

<table>
  <tr>
    <td align="center"><a href="docs/screenshots/movies-by-rating.png"><img src="docs/screenshots/movies-by-rating.png" width="390" alt="Plex movie library sorted by rating"></a><br><sub>Movies by rating</sub></td>
    <td align="center"><a href="docs/screenshots/interstellar-playback.png"><img src="docs/screenshots/interstellar-playback.png" width="390" alt="Interstellar playing from Plex with the timeline and playback controls visible"></a><br><sub>Interstellar · Plex playback</sub></td>
  </tr>
  <tr>
    <td align="center"><a href="docs/screenshots/better-call-saul.png"><img src="docs/screenshots/better-call-saul.png" width="390" alt="Better Call Saul on Plex, showing its six seasons and cast"></a><br><sub>Better Call Saul · Seasons and cast</sub></td>
    <td align="center"><a href="docs/screenshots/star-wars-search.png"><img src="docs/screenshots/star-wars-search.png" width="390" alt="Star Wars search results in the Plex movie library"></a><br><sub>Star Wars · Library search</sub></td>
  </tr>
</table>

Click any screenshot to enlarge. The screenshots show Video connected to Plex.
Film images and library artwork belong to their respective rights holders.

## Features

- Local and network playback with seeking, volume, speed, audio and subtitle controls.
- Desktop media controls with queue navigation, seeking and video thumbnails over MPRIS.
- Queues, native drag and drop, recent media, resume positions and session persistence.
- Plex, Jellyfin and Emby browsing, search, artwork, movie details and episode navigation.
- Account/profile isolation, protected profiles and keyring-backed credentials.
- System/theme fonts, light and dark themes, and partial French/Arabic translations.

## Install with Flatpak

Run these commands on an x86-64 Linux desktop with Flatpak.

```sh
flatpak remote-add --user --if-not-exists enzim https://flatpak.enzim.dev/enzim.flatpakrepo
flatpak install --user enzim dev.enzim.Video
```

If the launcher opens an older build, see [Flatpak troubleshooting](https://enzim.dev/docs/apps#install-with-flatpak).

## Build and run

Use Rust **1.99.1** and the native development libraries for GStreamer
(base/video/audio/app/GL), GLib/GIO, Wayland/XKB, Vulkan, desktop OpenGL, EGL
and GBM (with modifier allocation support). A C compiler and pkg-config are
required. The
minimum supported Rust version is **1.95**. Install GStreamer plugins for your
media; base, good, bad, ugly and libav provide broad codec coverage.

```sh
git clone https://github.com/enz1m/video.git
cd video
cargo fetch --locked
cargo build --locked
cargo run --locked -- /path/to/video.mkv
cargo run --locked -- --plex
```

The lockfile pins [enzUI](https://github.com/enz1m/enzui) and its foundation forks.
Cargo fetches them from GitHub. Wayland is the default. Build with
`--features x11` to enable X11.

## Video output

On Wayland, install the GStreamer GL plugin and the driver’s decoder plugin
(va or nvcodec). The GL sink converts decoded surfaces to RGB, tone maps
BT.2100 PQ and HLG for SDR, and blits into renderer-compatible DMA-BUFs.
The renderer retains each surface until it finishes sampling. A first-frame
thumbnail and explicit frame saves still read pixels back. Software decoding
can feed the same GL sink when the codec has no hardware decoder.

The standard RGBA sink remains available for software rendering, missing
plugins and unsupported imports. Set `ENZUI_VIDEO_DISABLE_GL=1` to select
it explicitly. This sink does not apply the GL tone mapper. The GL shader
uses an 8-bit RGB intermediate and assumes a 1000-nit HLG reference display.

## Opening media

Use the titlebar file control, a native file drop, a command-line path or Linux
“Open With”. Desktop file/URI launches forward to the running app. The
[desktop entry](assets/dev.enzim.Video.desktop) advertises the supported
video types. Register the entry and SVG icon with your desktop environment to
make Video appear in “Open With”; registration does not change default file
associations. Folders queue recognized video
extensions; individual files are probed by content. Use `--` before a filename
beginning with a dash.

See [format support](docs/FORMAT_SUPPORT.md) for containers, subtitles and codec
requirements, and [media services](docs/MEDIA_SERVICES.md) for discovery,
authentication and current service limitations. `--plex-server URL` connects to
a specified Plex address. The player's quality menu plays the original file or
asks the server for a transcode from 20 Mbps 1080p down to 720 kbps 360p;
offline downloads are not implemented.

Preferences, resume state and thumbnails use `$XDG_DATA_HOME/enzui-video`
(normally `~/.local/share/enzui-video`). `ENZUI_VIDEO_STATE_DIR` can select isolated
state for development. Tokens remain in Secret Service and are excluded from
preferences and diagnostics. Missing or locked keyring access leaves sign-in
session-only when possible.

The shared enzUI theme and the `dev.enzim.Video` override apply live to the
player and sign-in window. The interface uses system/theme fonts.

## Development

```sh
cargo fmt --all -- --check
ICED_TEST_BACKEND=software cargo test --locked --all-features -- --test-threads=1
cargo clippy --locked --all-targets --all-features -- -D warnings
```

The compact suite uses synthetic local media and loopback servers. No real media
account is needed. Keep private libraries, account data and temporary captures
outside version control.

Licensed under [MIT](LICENSE).
