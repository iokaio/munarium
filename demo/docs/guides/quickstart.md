# Local quickstart

Use Docker Engine/Desktop with Compose and Python 3.11+. The Linux Server image supports AMD64 and ARM64; the release's ARM64 certification ran under emulation. Commands run from this repository, with no adjacent checkout or cloud login.

```console
python -m pip install -r tools/requirements.txt
python tools/setup.py init
python tools/setup.py start --provider ollama
python tools/setup.py load --corpus support --provider ollama --approve
python tools/setup.py verify --corpus support
```

Open <https://localhost:5310/support> after trusting `.local/ca.crt`.
Initialization creates ignored `.env` with
six independent random secrets only when that file does not already exist. If
it exists, `init` leaves it unchanged, including any missing or empty settings.
Starting creates PostgreSQL, Server 1.6.0, Ollama, and the web app, then downloads
the completion and embedding models. Loading verifies source hashes, applies
the provider and shapes, binds runbook default models to your selected provider,
uploads documents, and builds indexes. `--approve` authorizes cutover only for
runs recorded by this checkout.

These defaults pin the published Server 1.6.0 digest. Back up an existing
installation before starting the new stack and reload its Ollama provider
configuration with the HTTPS endpoint. [Release compatibility](../releases/README.md)

## Trust the local CA

The `tls-init` job generates a CA and leaves for each Compose project on first
start. The certificates stay in the project's TLS volume across restarts.
`setup.py start` copies the public CA to `.local/ca.crt`. For a Compose project
started directly, copy it with:

```console
docker compose cp tls-distribute:/tls/trust/ca.crt .local/ca.crt
```

Import `.local/ca.crt` as a trusted root in the store your browser uses. On
Windows, use **Certificates – Current User** → **Trusted Root Certification
Authorities**. In a browser with its own trust store, import it in the browser's
certificate settings and enable trust for websites. Visit the HTTPS page again
and confirm the browser accepts the certificate. Remove the test root from that
store when you remove the project.

For corporate PKI, keep the PEM bundle `ca.crt` and each certificate chain and
key in a private directory outside the checkout. Set `DEMO_TLS_CERT_DIR` to that
directory before starting the stack. Name the pairs after the services, for
example `server.crt` and `server.key` or `demo-web.crt` and `demo-web.key`.
Each leaf must cover the DNS names used by its clients, including the Compose
service name and any browser name. Restart with `docker compose down` followed
by the start command so each listener reloads its certificates. The distribution
job adds the corporate CA to the client bundle. For a corporate deployment,
use the normal organization-managed browser trust store.

## Try proxy sign-on

For a loopback rehearsal, add `DEMO_PROXY_CLIENT_SECRET` and
`DEMO_PROXY_COOKIE_SECRET` to the ignored `.env`. Use two independent random
values and use URL-safe base64 of 32 random bytes for the cookie secret.
For the project's first proxy run, set `DEMO_PROXY_CONSOLE_AUTH=token` in
`.env` and start Server with the overlay. Enable console sessions after
Server has registered its replica:

```console
docker compose -f docker-compose.yml -f compose.proxy-sign-on.yaml --profile proxy-sign-on up -d server
docker compose -f docker-compose.yml -f compose.proxy-sign-on.yaml --profile proxy-sign-on exec -T server /munarium-server console-fleet enable --expected-replicas 1 --actor local-demo
```

Remove `DEMO_PROXY_CONSOLE_AUTH` from `.env` and start the full stack. The
project's database retains the fleet setting for later starts.

```console
docker compose -f docker-compose.yml -f compose.proxy-sign-on.yaml --profile proxy-sign-on up -d --build
```

Trust its CA, then open <https://localhost:4180/> and sign in using the
fixture account. The issuer serves only fictional identities and publishes its
discovery document at `https://issuer.localhost:19443`. Use this profile only on
loopback. The Server console's **Matrix** group hosts the operator pages when a
Matrix service is configured.

`verify --corpus support` checks the support runbook, populated active indexes
and document count. To check its actual page, retrieval and local-model answer:

```console
python tools/verify_demo.py --corpus support --allow-model-calls --family ollama
```

Omitting `--allow-model-calls` checks pages and applicable persona session scopes;
it does not test search or completion. Search can itself invoke model-based query
expansion. After loading all six corpora, omit `--corpus support` to check all six.

Load all six workspaces when ready:

```console
python tools/setup.py load --provider ollama --approve
python tools/setup.py verify
```

The default loopback ports are 5310 for the browser and 8080 for Server. Set `DEMO_HOST_PORT` and `SERVER_HOST_PORT` in `.env` if occupied. The supplied local gate bypass is restricted to Development. See [hosting](../ops/deployment.md) for external access.

With a custom browser port, pass the matching `--base-url` to `verify_demo.py`.
Its corpus names follow browser routes; setup names follow the data manifest.
See the [corpus-name mapping](corpora.md#corpus-names-and-browser-routes).

A complete bundled-data load and index build took approximately 32 minutes on
Windows with Docker Desktop allocated 12 CPUs and 32 GB RAM, using fresh database
and visitor volumes. All 70,415 source documents and 104 active collections matched
the manifest. Model downloads and image building are additional; hardware and disk
performance can change the time substantially. The database occupied about 3.5 GiB
after the full functional checks; reserve additional space for images, models,
extracted documents, backups, and a restore rehearsal. The support-only profile is the
smaller first-run option.

For a cloud provider, set its `MUNARIUM_SECRET_*` value privately in `.env`, then use the same `--provider anthropic`, `openai`, or `openrouter` argument for start and load. Model requests can incur charges. Inspect the provider YAML's model IDs and budgets before choosing it.

Stop with `docker compose --profile local-model stop`. Restart with the start command. Named volumes retain state; removing them destroys that installation's data. [Loading recovery](../ops/corpus-loading.md) explains interrupted runs.
