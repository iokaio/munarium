<!-- SPDX-License-Identifier: Apache-2.0 -->
# Support search with Munarium Lens

Compare how a support desk finds the right passage when an operator describes
the problem in their own words. The Python, C# and Rust commands each load the
same fictional Copper Finch knowledge base, run 12 questions, and print a
table of passage ranks and hit counts.

## Run locally

Use Linux containers and Docker Compose. The wrapper runs the repository's
capacity preflight before starting the stack. It builds the three runners and
starts PostgreSQL, Server and CPU Lens on a private Compose network. The models
ship in the Lens image. The stack publishes no host ports and needs no provider
account or API key.

From the repository root, use either wrapper with a dedicated project name.

```powershell
./src/lens-semantic-search/local.ps1 -Action test -Project demo-b-lens
```

```sh
sh src/lens-semantic-search/local.sh test demo-b-lens
```

| Action | What it does |
|---|---|
| `up` | Starts PostgreSQL, Server and Lens for the selected project. |
| `test` | Builds the runners, runs their check suites, exercises all three workflows, then removes the containers and network. |
| `down` | Removes the project's containers and network. The database and index artifacts remain available. |
| `clean` | Resets the project's volumes and removes its runner images. Reports remain on disk. |

Use a new project name for concurrent invocations. Each language creates its own
collection. The test writes each language's ordered evidence, shadow receipts
and rank table to the run directory it prints under
`artifacts/lens-semantic-search/test/`. Failed runs retain logs in that directory.
Use `clean` between runs to start with empty volumes when reusing a project
name. For a focused test, pass `-Language python` to PowerShell or add
`python` after the project name in the POSIX command. The default tests
all three languages and compares their rank tables.

## Follow the index changes

1. The runner uploads and verifies the 14 text sources, builds the hash index,
   checks extraction, verifies the sealed artifact and activates that exact index. It records the five ranked
   passages for each question.
2. It applies the Lens provider using the Server write token. With the
   management token it probes discovery, embedding and reranking, then binds the
   CPU INT8 models. The semantic build must produce one 768-dimensional vector
   per passage before the runner proceeds. The build advances the binding revision,
   which the runner reads again before the next configuration change.
3. It repeats two questions in shadow. The hash results still serve the
   caller. Server records semantic top-five overlap, top-one agreement and
   reranked positions in PostgreSQL. The test requires two successful
   comparisons of each kind for each language.
4. It enrolls the semantic index with embedding enabled, runs all 12
   questions, then rolls back to change the binding. It adds the reranker,
   reenrolls the same semantic index and repeats the questions. Each search
   must disclose successful execution of the configured stages.
5. It rolls back again and checks that Server serves the original hash index
   and the identical ordered passage identities, hashes and excerpts.

The isolated test operator authorizes both enrollments when you invoke the
wrapper. In a deployment, review your own shadow results before enrollment.
See [Server's Lens guide](https://github.com/iokaio/munarium/blob/958c8df42f5b599f53d9d729ab720c43bbe0c209/server/docs/guides/lens.md)
and the [inference endpoint lifecycle](https://github.com/iokaio/munarium/blob/958c8df42f5b599f53d9d729ab720c43bbe0c209/server/docs/guides/inference-endpoints.md).

The offline scorer for each language receives ranked results and the shared
answer key on a network-disabled container. The online runners and services
receive no answer key. A hit requires both the expected source path's filename
and the expected excerpt. The table shows the first matching rank or `-` when
the passage was outside the returned five. Its bottom rows count questions
with a hit at rank one and within ranks one through five. The wrappers compare
all three tables. The authored corpus and questions illustrate the workflow
and measure retrieval on this fixture.

## Recorded CPU run

Python, .NET and Rust returned the same ranks on Docker Desktop with Linux amd64
containers. Server built 14 of 14 semantic vectors, recorded two semantic and
two rerank shadow comparisons per client, and restored every ordered hash result.

| Hits | Hash | Semantic | Rerank | Rollback |
|---|---:|---:|---:|---:|
| Top 1 | 5/12 | 8/12 | 11/12 | 5/12 |
| Top 5 | 9/12 | 12/12 | 12/12 | 9/12 |

## Versions

| Component | Pin |
|---|---|
| Server | `iokaio/munarium:1.6.0@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` |
| Lens CPU | `iokaio/munarium-lens:1.6.0@sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| PostgreSQL 16.16 with pgvector | `pgvector/pgvector:pg16@sha256:484e838076e04939d27d3e176e91c86eea96236126023be8d3059761122e579f` |
| Python | PyPI `munarium-client==1.6.0` |
| C# | NuGet `Ioka.Munarium.Client` 1.6.0 |
| Rust | crates.io `munarium-client` 1.6.0, REST feature |

Fixture provenance and size are recorded in the
[fixture profile](../../../src/lens-semantic-search/fixture-profiles.yaml).
The profile's SHA-256 values are informational checksums for manual comparison
with the baseline fixture bytes.
The source, questions and key are original fictional Apache-2.0 text.
