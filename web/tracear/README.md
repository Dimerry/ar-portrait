# TraceAR vendored runtime

- Source: https://github.com/CagKebabi/TraceAR
- Version: `@tracear/sdk` 0.2.1
- License: MIT (see `LICENSE-TraceAR`)

Files are copied from the published npm package without modification, except
`index.js` imports use explicit `.js` extensions so they can be served directly
by the browser (the npm build relies on a bundler).

Used by `web/scan-tracear.js` through `/next/tracear/*`. No build step is
required; `scripts/build_web.sh` copies this directory into the web dist.
