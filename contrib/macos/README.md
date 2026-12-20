# macOS app rehearsal

Run **macOS app rehearsal** from GitHub Actions on a reviewed revision. The
workflow runs the locked workspace tests on Apple Silicon and builds the
release executable once on each native architecture. It combines both
executables into one app and checks the same ZIP on Apple Silicon and Intel.
Require all jobs to pass before using the rehearsal result. The development
artifact can exist while other checks are still running.

The `macos-development` artifact contains `SHA256SUMS` and
`eq-client-vX.Y.Z-universal-apple-darwin.zip`. The inner ZIP contains just
`Marginal Advantage.app`. The deployment target is macOS 13.0. The hosted
checks run on macOS 15 and do not establish compatibility with older systems.

## Directory install

Keep the app intact in a writable applications directory. It contains the
client, source revision and notices. Point it at a separate game installation.
For example, from the directory containing the app, run

```sh
"./Marginal Advantage.app/Contents/MacOS/eq-client" --eq-dir "/path/to/EverQuest"
```

A launcher can set `EQ_CLIENT_DIR` instead. The app does not discover an
installation on macOS by default. User settings live under
`~/Library/Application Support/eq-client`. Updates should stage a fresh app
in its own version directory and switch the active version after verification.
Never patch files inside a signed bundle.

## Before public distribution

The workflow signs locally with an ad hoc identity for testing. It has no
Apple credentials or release permissions. The checksum detects file damage.
It does not authenticate the publisher. Keep development archives out of the
update feed.

For a public build, confirm the bundle identifier and sign the universal app
with a Developer ID Application certificate, hardened runtime and a secure
timestamp. Submit a ZIP of that app to Apple's notary service. After acceptance,
staple and validate the ticket on the app, then create a **new** ZIP. Verify
the extracted signature, Gatekeeper assessment and native startup on both
architectures before publishing the final archive and its authenticated digest.
Keep the full release test gates. Exercise rendering, audio, input and a real
launcher install and rollback on a Mac before claiming gameplay support.

See [Apple's packaging guide](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution)
and [notarization guide](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
