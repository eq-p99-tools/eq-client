# Measuring final client downloads

The tag workflow always stages Windows and Linux into one seven-file
`ma-release` artifact. When `ENABLE_MACOS` is `true`, the signed Mac image
and its separate checksum can arrive later. Neither changes
`eq-client-release.json` or `SHA256SUMS`. Older releases retain their
original inventories.

Use Python 3.11 or later in a clean checkout of the verified release commit. First run each platform's build and smoke checks, including signing and notarization where applicable. Stage the final files with their original versioned names and the same `SOURCE_COMMIT` as the Windows job.

When shipping a Mac disk image, give the Mac verifier a third argument pointing to a fresh file outside the upload folder. The verifier measures the universal executable in the installed copy after detaching the image. Use the same final, stapled image during collection. Pass this intermediate record only between trusted jobs in the same run.

```bash
EXPECTED_TEAM="$APPLE_TEAM_ID" bash contrib/macos/verify.sh "$mac_dist" "$(uname -m)" "$work/mac-record.json"
```

## Measure the Mac image separately

The Mac workflow checks the final signed DMG against the signing digest.
It compares the two native receipts byte for byte and verifies their digest
before running `collect`. Put the verified DMG and a `SOURCE_COMMIT` file
containing the reviewed source followed by one LF in a fresh directory.

```bash
python3 -B contrib/release_metadata.py collect \
    --dist "$mac" --tag "$TAG" --source "$SOURCE" --run-id "$GITHUB_RUN_ID" \
    --target universal-apple-darwin --mac-record "$work/mac-record.json" \
    --output "$work/eq-client-macos.json"
```

The `macos-metadata` run artifact retains this record for review. The
public addition consists only of the signed DMG and `SHA256SUMS-macos`,
attested by the shared late workflow. Check both independently of the
original seven files. A reader cannot infer Mac availability from the
Windows and Linux metadata.

Keep the complete Cargo version (for example `0.1.2-rc.1`) in the metadata,
package names, `--version` output, and Windows file and product strings.
Windows numeric fields use `0.1.2.0`. The two numeric macOS bundle versions
use `0.1.2` and `MAClientVersion` carries the full version. Numeric fields
alone cannot distinguish candidates from a stable build.

Schema 1 identifies the product, Cargo version, tag, full commit and decimal run ID. Each asset records its target, Rust triples, format, filename, byte count and lowercase SHA-256. The nested executable path is relative to the portable installation root. Windows and Linux keep the versioned download name. The AppImage is itself the executable. Both Mac architectures share the same app and executable digest. Linux and macOS builds are unsupported during development.

Collection checks source and package identity against the requested inputs. The release workflow must verify the complete inventory, tag protection, signatures and provenance separately. Treat metadata from an unauthenticated download as untrusted. Launchers should use independently authenticated pins for detection without executing files.

Run the portable tests with `python3 -B -m unittest discover -s contrib -p test_release_metadata.py`.

## Staging Windows and Linux together

Use the `stage` command to reproduce the two-platform release artifact after the Windows signature and smoke checks and the entire Linux AppImage workflow succeed. Download `windows-x64` and `linux-x64-appimage` from that run into separate fresh directories. Take the Windows digest from the signing job's `signed-sha256` output and the Linux digest from the reusable workflow's `digest` output. Require both jobs to succeed even if an output is already available.

```bash
python3 -B contrib/release_metadata.py stage \
    --windows "$windows" --linux "$linux" --output "$work/combined" \
    --windows-sha256 "$SIGNED_SHA256" --linux-sha256 "$APPIMAGE_SHA256" \
    --tag "$TAG" --source "$SOURCE" --run-id "$GITHUB_RUN_ID"
```

The output directory must be new. Staging checks the exact input filenames, both executable digests, Windows checksums, notices and source. It preserves both packages byte for byte and writes `eq-client-release.json`. The combined `SHA256SUMS` covers the EXE, AppImage, LICENSE, THIRD-PARTY-NOTICES.md, SOURCE_COMMIT and JSON in that order. The draft job in `release.yml` lists these seven files. The shared workflow requires exactly that list and checks the checksums and source commit. This command alone checks the contents of `eq-client-release.json`. It does not publish or authenticate the inputs.

### Older combined releases

For a historical eight-file inventory only, the stage command also accepts
`--macos "$mac"`, `--macos-sha256 "$DMG_SHA256"` and
`--mac-record-sha256 "$RECORD_SHA256"` together. That directory must
contain only the versioned DMG and `mac-record.json`. The original combined
metadata and checksums include the DMG. The current tag workflow omits
those options.
