// SPDX-License-Identifier: Apache-2.0
import { setTimeout as delay } from "node:timers/promises";
import { createHash } from "node:crypto";

export const tls = process.env.SMOKE_SCHEME !== "http";
export const server = `${tls ? "https" : "http"}://server:8080`;
export const matrix = `${tls ? "https" : "http"}://matrix:8180`;
const lens = `${tls ? "https" : "http"}://lens:8787`;
export const proxy = "https://proxy:4180";
export const credentials = [];
export const pierContract = `apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: {name: pier-register, version: 1}
spec:
  source: harbour-register
  description: List the piers and their recorded names.
  statementByDialect:
    postgres: {inline: "SELECT id, name FROM piers ORDER BY id"}
  reads: {tables: [piers], columns: [id, name]}
  result:
    columns:
      id: {type: int64, key: true}
      name: {type: string}
    columnOrder: [id, name]
    orderBy: [id]
  policy: {authorization: source_native}
  limits: {maxRows: 25, maxBytes: 16384, timeoutMs: 3000}
  evidence: {retentionDays: 30, replayLevel: sealed_result}
  verifiedQuestions:
    - question: Which piers are listed?
      expect: {rows: 1}
`;

export async function ready(origin, path, initiallyUnavailable = [502, 503]) {
  for (let attempt = 0; attempt < 120; attempt++) {
    const response = await fetch(origin + path, { signal: AbortSignal.timeout(1500) }).catch((error) => {
      const code = error.cause?.code ?? "";
      if (/CERT|SELF_SIGNED|VERIFY_LEAF|SSL/i.test(code)) {
        throw new Error(`${origin}${path} TLS check failed: ${code}`);
      }
      return null;
    });
    if (response && !initiallyUnavailable.includes(response.status)) {
      if (!response.ok) throw new Error(`${origin}${path} readiness returned ${response.status}`);
      return;
    }
    await delay(1000);
  }
  throw new Error(`${origin}${path} readiness timed out`);
}

function api(origin, token, uid = "harbour-fixture") {
  if (!token) throw new Error(`Missing disposable test credential for ${origin}`);
  credentials.push(token);
  return async (method, path, body) => {
    const contentType = typeof body === "string" ? "text/yaml" : "application/json";
    const response = await fetch(origin + path, {
      method,
      headers: {
        authorization: `Bearer ${token}`,
        "x-munarium-uid": uid,
        "content-type": contentType,
      },
      body: typeof body === "string" ? body : JSON.stringify(body),
      signal: AbortSignal.timeout(60_000),
    });
    if (!response.ok) {
      // Problem bodies can contain connection information. Report only the
      // status and a problem slug, never the fixture's credentials.
      const problem = await response.json().catch(() => ({}));
      const slug = typeof problem.type === "string" ? /[\w-]+$/.exec(problem.type)?.[0] : "";
      throw new Error(`${method} ${origin}${path} returned ${response.status} ${slug ?? ""}`);
    }
    return response.headers.get("content-type")?.includes("json") ? response.json() : response.text();
  };
}

function asset(kind, name, spec) {
  return `apiVersion: munarium.ioka.io/v1
kind: ${kind}
metadata: {name: ${name}, version: 1}
spec:
${spec}`;
}

function folderScope(name, path, sourceClass) {
  const hash = createHash("sha256").update("matrix-document-folder-scope@1\0");
  for (const value of [name, path, sourceClass]) {
    const length = Buffer.alloc(8);
    length.writeBigUInt64BE(BigInt(Buffer.byteLength(value)));
    hash.update(length).update(value);
  }
  return `folder:${hash.digest("hex")}`;
}

export async function seed(interim) {
  await Promise.all([ready(server, "/version"), ready(matrix, "/version"),
    ready(lens, "/readyz"), ready(proxy, "/ping")]);
  const rw = api(server, process.env.SMOKE_RW);
  const mgmt = api(server, process.env.SMOKE_MGMT);
  const matrixRw = api(matrix, process.env.SMOKE_MATRIX_RW);
  credentials.push(process.env.SMOKE_MATRIX_RO);

  const doc = "The north pier opens after the tide board and the gate have been checked.";
  await rw("POST", "/v1/shapes", asset("Shape", "harbour-documents", `
  fact:
    schema:
      type: object
      properties:
        subject: {type: string}
        key: {type: string}
        value: {type: string}
      required: [subject, key, value]
    supersession: {identity: [subject, key]}
  chunking: {strategy: para@1, max_chars: 900}
  indexing: {rrf_k: 60, candidate_n: 50}
`));
  await rw("POST", "/v1/chronology-rules", `apiVersion: munarium.ioka.io/v1
kind: ChronologyRules
metadata: {name: harbour-order}
spec:
  order:
    - {before: inspection.date, after: opening.date}
`);
  const collection = await rw("POST", "/v1/collections", {
    name: "harbour-handbook", shape_ref: "harbour-documents@1",
    description: "Opening procedures for the north pier.",
  });
  const collectionId = collection.collection_id ?? collection.id;
  if (!collectionId) throw new Error("Collection creation did not return an id");
  await rw("POST", "/v1/ingest", {
    filename: "handbook/north-pier.md", media_type: "text/markdown",
    content_base64: Buffer.from(doc).toString("base64"), collections: ["harbour-handbook"],
  });
  await rw("POST", "/v1/runbooks", asset("Runbook", "harbour-handbook", `
  sources: {container: sources, prefix: ""}
  collections:
    - name: harbour-handbook
      shape: harbour-documents@1
      accessLevel: 0
      sources: {filenamePrefix: "handbook/", mediaTypes: [text/markdown]}
  retrieval: {topK: 6, rrfK: 60, candidateN: 50}
  steps:
    - resolveSources: {}
    - buildIndex: {}
    - verify: {}
    - cutover: {approval: required}
    - retireOld: {keep_versions: 2}
`));
  const token = await mgmt("POST", "/v1/access-tokens", {
    uid: "harbour-reader", access_level: 0, scopes: ["query"], ttl_secs: 3600,
  });
  const query = api(server, token.token, "harbour-reader");
  const session = await query("POST", "/v1/runbooks/harbour-handbook/sessions");
  const job = await rw("POST", "/v1/index-build-jobs", { kind: "direct", collection_id: collectionId });
  const run = await rw("POST", "/v1/runbooks/harbour-handbook/runs");
  if (!interim) {
    let build = job;
    for (let attempt = 0; attempt < 60 && ["pending", "running"].includes(build.state); attempt++) {
      await delay(1000);
      build = await rw("GET", `/v1/index-build-jobs/${job.job_id}`);
    }
    if (build.state !== "succeeded") {
      throw new Error(`Fixture index build ended in ${build.state}: ${build.error_code ?? "no error code"}`);
    }
  }

  await rw("POST", "/v1/providers", asset("ProviderConfig", "harbour-lens", `
  provider: openai-compatible
  endpoint: ${lens}/v1
  models:
    embed: [lens-reference/embedding-v1-64d]
    rerank: [lens-reference/rerank-v1]
  inference:
    embedDimensions: 64
    allowTestBackend: true
  budgets: {dailyTotalTokens: 10000}
`));
  await mgmt("POST", "/v1/providers/harbour-lens/inference-probe");
  await mgmt("PUT", `/v1/collections/${collectionId}/inference`, {
    expected_revision: 0, provider_config: "harbour-lens",
    embedding: { model: "lens-reference/embedding-v1-64d", policy: "prefer" },
    rerank: { model: "lens-reference/rerank-v1", policy: "prefer" },
  });
  let rollbackCollection;
  if (!interim) {
    const enrolled = await rw("POST", "/v1/collections", {
      name: "harbour-log", shape_ref: "harbour-documents@1",
      description: "Daily log of pier inspections.",
    });
    rollbackCollection = enrolled.collection_id ?? enrolled.id;
    const binding = await mgmt("PUT", `/v1/collections/${rollbackCollection}/inference`, {
      expected_revision: 0, provider_config: "harbour-lens",
      rerank: { model: "lens-reference/rerank-v1", policy: "prefer" },
    });
    await mgmt("POST", `/v1/collections/${rollbackCollection}/inference/enroll`, {
      expected_revision: binding.revision,
    });
  }

  await matrixRw("POST", "/v1/assets", asset("DataSource", "harbour-register", `
  adapter: postgres
  connection: {host: postgres, database: source, schema: public, sslmode: require}
  credentialRef: source-reader
  egress: {allowHosts: [postgres]}
  role:
    mustBe: {readOnly: true, subjectToRowSecurity: true, notOwner: true}
  authorization: {strategy: source_native}
  limits: {maxRows: 100, maxBytes: 65536, statementTimeoutMs: 3000, budgetPerHour: 500}
  snapshot: {kind: pg_snapshot, replayLevel: sealed_result}
  schemaFingerprint: {onDrift: refuse}
  sync:
    mode: cdc
    entity: {table: piers, key: [id]}
    projection: [id, name, opened]
`));
  await matrixRw("POST", "/v1/assets", asset("ClaimMapping", "pier-state", `
  source: harbour-register
  mode: authoritative
  entity:
    table: piers
    key: [id]
    subjectTemplate: "pier.{id}"
  properties:
    name: {column: name, type: string}
  temporal:
    validTime: {column: opened}
    transactionTime: {fromSource: true}
  changes:
    name: {onUpdate: update, onBackdated: requires_review}
  authority:
    - property: name
      validFrom: "2026-01-01"
      validTo: "2027-01-01"
      precedence: source_over_document
      conflict: preserve_and_disclose
`));
  await matrixRw("POST", "/v1/assets", pierContract);
  if (!interim) {
    const today = new Date().toISOString().slice(0, 10);
    const sliceContract = pierContract
      .replace("name: pier-register", "name: pier-slice")
      .replace("  statementByDialect:", "  parameters:\n    as_of: {type: date, required: true}\n  statementByDialect:")
      .replace("FROM piers ORDER", "FROM piers WHERE opened < :as_of ORDER")
      .replace("columns: [id, name]}", "columns: [id, name, opened]}")
      .split("  verifiedQuestions:")[0];
    await matrixRw("POST", "/v1/assets", sliceContract);
    await matrixRw("POST", "/v1/assets", asset("QueryDocument", "harbour-daily-register", `
  outputPrefix: reports/harbour-daily-register
  authorizationClass: {accessLevel: 0, compartments: []}
  slices: {dates: ["${today}"]}
  sections:
    - name: piers
      contract: pier-slice@1
      sourceClass: readers
      parameters: {as_of: {slice: true}}
`));
    const view = `
  source: harbour-register
  measures:
    pier_count: {type: int64, additivity: additive}
  dimensions:
    name: {type: string}
  filters: {allowedDimensions: [name]}
  maxDimensions: 1
  limits: {maxRows: 25, maxBytes: 16384, timeoutMs: 3000}
  evidence: {retentionDays: 30, replayLevel: sealed_result}
  verifiedQuestions:
    - question: How many piers are registered?
      intent: {measures: [pier_count]}
      expect: {rows: 1}
`;
    await matrixRw("POST", "/v1/assets", asset("MetricView", "pier-metrics", `${view}  view: public.pier_metrics\n`));
    await matrixRw("POST", "/v1/assets", asset("DataView", "pier-counts",
      view.replace("pier_count: {type", "pier_count: {op: count, type") + "  table: piers\n"));
  }
  await matrixRw("POST", "/v1/assets", asset("DocumentSource", "harbour-notices", `
  connector: folder
  connection: {settings: {path: notices}}
  egress: {allowHosts: []}
  scope:
    id: "${folderScope("harbour-notices", "notices", "readers")}"
    include: ["**/*.md"]
    exclude: []
    mediaTypes: [text/markdown]
  maxBytes: 1048576
  sourceClass: readers
  serverTargets:
    readers:
      label: harbour-handbook
      pathPrefix: uploads/harbour-notices
      principal: harbour-loader
      credentialRef: env:SMOKE_RW
  unmapped: skip
`));
  const matrixSync = await matrixRw("POST", "/v1/datasources/harbour-register/sync", {});

  return {
    collection: collectionId, token: token.jti, session: session.session_id,
    job: job.job_id, run: run.run_id, matrixJob: matrixSync.jobs?.[0], rollbackCollection,
  };
}
