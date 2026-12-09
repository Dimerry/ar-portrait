# Third-party notices

ar-portrait itself is licensed under the MIT License; see [`LICENSE`](./LICENSE).

## TraceAR core

- Component: `tracear-core` (vendored at `app/tracear-core/`)
- License: MIT
- Copyright: Ahmet Güleş
- Upstream: <https://github.com/CagKebabi/TraceAR>
- Maintained fork used here: <https://github.com/Dimerry/TraceAR>
- License text: [`app/tracear-core/LICENSE`](./app/tracear-core/LICENSE)

The web runtime is vendored at `web/tracear/` and includes its own
`LICENSE-TraceAR`.

## Rust dependencies

- 376 external crates from crates.io (exact versions in
  `app/Cargo.lock` and `web/Cargo.lock`).
- No GPL, AGPL or SSPL dependencies were found.
- The dependency graph is predominantly MIT / Apache-2.0 / BSD / ISC / Zlib.
- Notable exceptions:
  - `xxhash-rust`: BSL-1.0 (Boost Software License)
  - `r-efi`: `MIT OR Apache-2.0 OR LGPL-2.1-or-later` (MIT/Apache option used)

A machine-readable list can be produced with:

```bash
cargo metadata --format-version 1 --manifest-path app/Cargo.toml \
  | jq -r '.packages[] | [.name,.version,(.license // "UNKNOWN")] | @tsv'
```

## Fonts

See [`app/fonts/LICENSES.md`](./app/fonts/LICENSES.md) and the full
[`app/fonts/OFL-1.1.txt`](./app/fonts/OFL-1.1.txt).

## Runtime container

The Docker image is based on Debian bookworm and installs Debian packages.
Those packages keep their own licenses; their copyright files are carried in
the image under `/usr/share/doc/<package>/copyright`.

Notable components:

| Package | License |
|---|---|
| CUPS / cups-daemon | Apache-2.0 with GPL2/LGPL2 exception |
| cups-filters | GPL-2+ |
| gutenprint / printer-driver-gutenprint | GPL-2+ |
| libheif | LGPL-3+ |
| ffmpeg | LGPL-2.1+ (depending on build options) |

These programs are invoked as separate processes; they are not linked into
the Rust server binary. The packages are unmodified Debian binaries. Their
corresponding source is available from Debian mirrors and
<https://snapshot.debian.org/>, and the installed versions can be listed with
`dpkg -l` inside the image.

The image also contains the Debian base system (GPL/LGPL and other
licenses). If you redistribute the image, keep the Debian copyright files
and provide a source offer or source pointer for the GPL/LGPL packages.

## Image status

This file currently lives in the repository only. The Docker image does not
yet include it or the font license texts; adding them to the image is a
separate change.
