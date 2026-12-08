# TraceAR vendored runtime

- Source: https://github.com/Dimerry/TraceAR (maintained fork of
  https://github.com/CagKebabi/TraceAR)
- Version: `0.3.0-photon.1` (see `VERSION`)
- License: MIT (see `LICENSE-TraceAR`)

Files are copied from the SDK tarball attached to the GitHub release
`v0.3.0-photon.1`, except `index.js` imports use explicit `.js` extensions so
they can be served directly by the browser (the npm build relies on a
bundler). No other modifications.

Used by `web/scan-tracear.js` through `/next/tracear/*`. No build step is
required; `scripts/build_web.sh` copies this directory into the web dist.

Upgrade procedure: download `tracear-sdk-vX.Y.Z-photon.N.tar.gz` and its
`.sha256` from the release, verify, copy `dist/*.js` and `dist/wasm/*` here,
re-apply the `.js` import extensions in `index.js`, and update `VERSION`.
