# Legacy PostgreSQL retrieval goldens

The expected files were captured from `32ebb55` before applying the review
fixes. An archive of that commit was unpacked inside this worktree's
`server/target` directory. A temporary capture test in the archive used
`legacy-inputs.json` and the baseline `chunk_text` and `provenance::locations`
functions to write `legacy-offline.json`.

The same test used a fresh PostgreSQL database to build the shape,
collection, and direct versions with the fixture tenant, collection ID,
shape, watermark and 2,000-byte default held fixed. It exported their
chunk IDs, paths, source hashes, text and metadata to `legacy-db.json`
and recorded the three version IDs. The committed tests compare against
those files. The offline test also parses the default shape and checks the
shape and collection recipe hashes against the IDs captured in PostgreSQL.
