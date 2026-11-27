# On Air for Popamp

A [Popamp](https://github.com/popamp/popamp) broadcast plug-in: it sends
what Popamp plays to an [Icecast](https://icecast.org) server, as Ogg
Opus, so your listeners hear your playlist live. Each new track starts a
new stream with the track's title and artist, which listeners' players
show. While nothing plays, the station sends silence and stays on air.

The encoder is libopus 1.3.1 itself, through
[unsafe-libopus](https://crates.io/crates/unsafe-libopus), a translation
of its C source into Rust. So the plug-in is one WebAssembly module with
nothing to install beside it. On a desktop PC, encoding takes about 3%
of one core.

## Install

You need a Popamp Plus whose plug-in API is 1.2 or newer, which means
the release after 1.3.0. Clone the plug-in into Popamp's plug-ins folder:

```sh
git clone https://github.com/popamp/plugin-onair ~/.local/share/popamp/plugins/onair
```

The folder must be called `onair`, the plug-in's id. Then in Popamp,
open Preferences > Plug-ins, tick On Air and fill in its page:

- **Server**: the server's `host:port`, a secure connection if the
  server takes TLS, the mount point, the user name (`source` unless
  your host says otherwise), and the source password.
- **Station**: the name, genre, description and website listeners see,
  and whether the station is listed in the public directory.
- **Sound**: the bitrate (128 kbps by default), stereo or mono, and
  whether to connect again after a drop.
- **Access**: the server again, under "Servers it may send to". The
  plug-in may connect only to the servers you name here, and to no
  other.

Then press **Start broadcasting**. If the server refuses the password
or the mount point, or cannot be reached, the broadcast ends and Popamp
says why. If the connection drops while on air, the plug-in waits 5 s
and connects again, unless you turned that off.

To update: `git pull` in that folder.

## What it sends

Ogg Opus at 48 kHz, 32 to 256 kbps, in pages of 200 ms. Tracks at other
rates are resampled with a windowed sinc. The sound is what you hear
before the volume control: turning Popamp down does not make the station
quieter. If the network is too slow for the bitrate, whole pages are
skipped, so listeners hear a gap and the stream itself stays intact.

It needs Icecast 2.4 or newer, which takes a source by HTTP `PUT`.
SHOUTcast and MP3 are not supported yet. Icecast 2.4 does not show an
Opus stream's titles on its status page, although listeners' players
show them. It needs no permissions besides the servers you name.

## Build

```sh
rustup target add wasm32-unknown-unknown   # once
./build.sh                                 # writes plugin.wasm
cargo test --release                       # the station, natively
```

`plugin.wasm` is committed, so cloning the repository installs a working
plug-in; rebuild it with `./build.sh` whenever `src/` changes.

The code is split by job:

- `src/station.rs` is the station: the connection from request to drop,
  encoding, pages and titles. Its tests run against a fake server.
- `src/icecast.rs` is the source protocol.
- `src/ogg.rs` writes the pages. Its checksum is tested against a page
  written by FFmpeg.
- `src/opus.rs` is the encoder. Its tests decode what it encodes.
- `src/resample.rs` changes the sample rate.
- `src/settings.rs` reads the settings.
- `src/lib.rs` holds the calls `start`, `feed`, `track` and `stop`, which
  are described in
  [popamp-plugin-api](https://github.com/popamp/popamp-plugin-api).

## Licence

MIT or Apache-2.0, at your choice. libopus, built into `plugin.wasm`, is
under the BSD 3-clause licence in `LICENSE-libopus`.
