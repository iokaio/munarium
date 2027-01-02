# Release versions and compatibility

To choose a client, open [compatibility.json](../compatibility.json) at the revision
you plan to use. Find its service and client in `combinations`, check the transports
and gaps, then look up the package, registry and minor ranges under `support`.
Check [registry availability](../clients/README.md#installation-and-publication)
before installing a package.

## Reading format 1

- `services` gives each product's prepared source and last published image.
  They can differ during preparation.
- `contracts` uses the same service keys. The OpenAPI specification version,
  API version, MMP major and Matrix wire version have separate meanings.
  The Matrix entry identifies the bundle and both revisions in the
  [Server pin](../server/src/munarium-core/src/matrix_pin.rs).
  Lens has a [proposed endpoint profile](../lens/docs/reference/endpoint-profile.md)
  and SHA-256 hashes of local fixtures. Its contract version is null.
- A `declared` row describes a client target or a configured default.
  The [Server](../clients/compatibility.json) and [Matrix](../matrix/clients/compatibility.json)
  client statements are reproduced under `support`. Use their ranges for other
  patches and minors. An `unverified` row identifies inputs for which the
  repository has no matching release result. An absent combination is unknown.
- A `tested` row would require a receipt for the exact released artifacts,
  contract and transport. The current inputs contain no such receipts. The
  checker rejects that claim, including claims based on candidate runs.

## Preparing a version

Run from the repository root with Python 3.11 or later. Check a clean tree first.
Use `--product server`, `--product matrix` or `--product lens` to check just
that directory. Omit the option to include cross-product references and the
suite record.

```console
python scripts/check_release_versions.py --inventory
python scripts/check_release_versions.py --prepare server=X.Y.Z --dry-run
python scripts/check_release_versions.py --prepare server=X.Y.Z --write
```

Replace `server` and `X.Y.Z` with the product and its approved stable version.
The command sets `prepared_source` in the corresponding
[Server](../server/release-versions.json), [Matrix](../matrix/release-versions.json)
or [Lens](../lens/release-versions.json) file. You can instead edit that one
field and run the last two commands without `--prepare`. Installation pins
follow `published_image`. Change that field only after verifying publication.
Keep dated evidence and digest pins with the releases they describe.

The Code Mode worker is released with Server and has a
[record of its own](../server/compute/release-versions.json). Its
`prepared_source` must equal Server's. It can also name the next patch, minor or
major release while the worker is ahead of Server. Preparing Server raises a
worker that is behind. If the worker is ahead of the version that you prepare,
the command stops, because a release needs one version for Server, its chart and
the worker. `published_image` is `null` until the first worker image is
published, and then equals Server's.

Review the proposed file and line changes. Both update modes list work that
belongs to another tool or release owner. A successful update can still have
pending owner work. The checker never runs those commands. Follow these steps.

1. Refresh the affected product's local packages with
   `cargo update --workspace --offline` in its directory, and for Server also in
   `server/compute`. Check the lock diff.
2. Regenerate OpenAPI from the affected Server or Matrix binary using the
   printed command. After Server OpenAPI changes, run
   `python scripts/generate_server_api.py` at the root.
3. Keep client manifests authoritative. Server clients can target an earlier
   patch of the prepared minor. A Matrix release requires its client owner to
   prepare matching manifests, constants and compatibility declarations.
   Run both client checks below. Follow the [Matrix contract procedure](../server/contract/README.md)
   for a separate wire change. Preserve applied migrations and recorded history.
4. Refresh the suite data, review the diff and run the read-only checks.

```console
python clients/check_compatibility.py
python matrix/clients/check_compatibility.py
python scripts/check_release_versions.py --write
python scripts/check_release_versions.py
git diff --check
```

The final version check validates the format and compares the file with freshly
generated data. It checks local inputs only. See [release ownership](monorepo.md)
before preparing tags or images.

## What the inventory counts

The checker scans tracked and new non-ignored text files. For a clean source
archive without Git metadata, pass `--root PATH`. Use only a clean export
because the archive scan cannot apply Git ignore rules. Each occurrence of
a full numeric version counts once. The summary shows the source and image
values, grouped by the named product or enclosing component. Shared files
default to Server. The generated suite record is compared separately.

| Kind | Rule |
|---|---|
| Current | Product declarations, local Cargo packages, builds, Helm app versions, installation pins and explicit current-version statements. Client-owned Matrix fields must agree. |
| Historical | Changelogs, design and roadmap snapshots, dated results, upgrade notes, feature introductions and descriptive release context in existing guides. |
| Example | Demo, fixture, test, lab and conformance inputs, except fields bound by a current rule. |
| Other | Chart package versions, dependencies, client packages, contract numbers, tool versions and independently owned metadata. |

The [checker](../scripts/check_release_versions.py) reports unclassified
mentions even when the number happens to agree. For a new kind of reference,
add a path or context rule and a [regression test](../scripts/test_release_versions.py).
Use explicit wording such as `Current Lens version X.Y.Z` for a prepared
source or the full image name and tag for an installation. The checker
recognizes these conventions. It cannot infer the intent of arbitrary prose.
