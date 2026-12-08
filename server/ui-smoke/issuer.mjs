// SPDX-License-Identifier: Apache-2.0
// Disposable OIDC fixture. All identities are fictional, and its
// signing key and single-use authorization codes exist only in this process.
import { createHash, generateKeyPairSync, randomBytes, randomUUID, sign } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:https";

const issuer = process.env.Q01_ISSUER ?? "https://issuer:8443";
const clientId = process.env.Q01_CLIENT_ID ?? "smoke-console";
const callback = process.env.Q01_CALLBACK ?? "https://proxy:4180/oauth2/callback";
const privateClientSecret = process.env.SMOKE_OIDC_SECRET;
if (!privateClientSecret) throw new Error("Missing disposable OIDC client secret");

const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const kid = randomUUID();
const jwk = { ...publicKey.export({ format: "jwk" }), kid, use: "sig", alg: "RS256" };
const codes = new Map();
const sso = new Map();
const ssoCookie = "__Host-q01_sso";
const user = {
  sub: "smoke-operator",
  name: "Harbour Operator",
  preferred_username: "operator",
  email: "operator@example.test",
  email_verified: true,
};
const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");

const groups = process.env.Q01_GROUPS?.split(",");
const choices = groups && {
  management: { groups: [groups[0]] },
  viewer: { groups: [groups[1]] },
  unmapped: { groups: [] },
  overage: { hasgroups: true },
};

function idToken(nonce, choice) {
  const now = Math.floor(Date.now() / 1000);
  const header = encode({ alg: "RS256", typ: "JWT", kid });
  const identity = choice ? {
    ...user, ...choices[choice], sub: choice, name: choice,
    preferred_username: choice, email: `${choice}@example.test`,
    // Use an opaque, incompressible claim to exercise the real proxy's
    // cookie splitting without granting any additional authority.
    fixture_padding: randomBytes(1600).toString("base64url"),
  } : user;
  const claims = encode({ ...identity, iss: issuer, aud: clientId, iat: now, exp: now + 3600, nonce });
  const input = `${header}.${claims}`;
  return `${input}.${sign("RSA-SHA256", Buffer.from(input), privateKey).toString("base64url")}`;
}

function json(response, value, status = 200) {
  response.writeHead(status, { "content-type": "application/json", "cache-control": "no-store" });
  response.end(JSON.stringify(value));
}

const server = createServer({
  key: readFileSync("/tls/issuer.key"),
  cert: readFileSync("/tls/issuer.crt"),
}, async (request, response) => {
  const { pathname, searchParams: query } = new URL(request.url, issuer);
  const session = (request.headers.cookie ?? "").split(/;\s*/)
    .find((cookie) => cookie.startsWith(ssoCookie + "="))?.slice(ssoCookie.length + 1);

  if (choices && request.method === "GET" && pathname === "/end-session") {
    const target = new URL("/", callback).href;
    if (query.get("post_logout_redirect_uri") !== target) {
      return json(response, { error: "invalid_post_logout_redirect_uri" }, 400);
    }
    sso.delete(session);
    response.writeHead(302, {
      location: target,
      "set-cookie": `${ssoCookie}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0`,
      "cache-control": "no-store",
    });
    return response.end();
  }

  if (request.method === "GET" && pathname === "/.well-known/openid-configuration") {
    return json(response, {
      issuer,
      authorization_endpoint: `${issuer}/authorize`,
      token_endpoint: `${issuer}/token`,
      jwks_uri: `${issuer}/jwks`,
      id_token_signing_alg_values_supported: ["RS256"],
      response_types_supported: ["code"],
      subject_types_supported: ["public"],
      token_endpoint_auth_methods_supported: ["client_secret_basic", "client_secret_post"],
      code_challenge_methods_supported: ["S256"],
    });
  }
  if (request.method === "GET" && pathname === "/jwks") {
    return json(response, { keys: [jwk] });
  }
  if (request.method === "GET" && pathname === "/authorize") {
    if (query.get("client_id") !== clientId || query.get("redirect_uri") !== callback ||
        query.get("response_type") !== "code" || query.get("code_challenge_method") !== "S256" ||
        !query.get("code_challenge") || !query.get("state")) {
      return json(response, { error: "invalid_request" }, 400);
    }
    const choice = sso.get(session) ?? query.get("fixture_user");
    if (choices && !Object.hasOwn(choices, choice)) {
      const links = Object.keys(choices).map((name) => {
        const next = new URL(pathname, issuer);
        next.search = query.toString();
        next.searchParams.set("fixture_user", name);
        return `<li><a href="${next.href.replaceAll("&", "&amp;")}">${name}</a></li>`;
      });
      response.writeHead(200, { "content-type": "text/html", "cache-control": "no-store" });
      return response.end(`<!doctype html><title>Disposable sign-in</title><ul>${links.join("")}</ul>`);
    }
    const code = randomUUID();
    codes.set(code, { challenge: query.get("code_challenge"), nonce: query.get("nonce"), choice: choices && choice });
    setTimeout(() => codes.delete(code), 60_000).unref();
    const redirect = new URL(callback);
    redirect.searchParams.set("code", code);
    redirect.searchParams.set("state", query.get("state"));
    const headers = { location: redirect.href, "cache-control": "no-store" };
    if (choices && !sso.has(session)) {
      const id = randomUUID();
      sso.set(id, choice);
      setTimeout(() => sso.delete(id), 3600_000).unref();
      headers["set-cookie"] = `${ssoCookie}=${id}; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=3600`;
    }
    response.writeHead(302, headers);
    return response.end();
  }
  if (request.method === "POST" && pathname === "/token") {
    let body = "";
    for await (const chunk of request) {
      body += chunk;
      if (body.length > 8192) return json(response, { error: "invalid_request" }, 413);
    }
    const form = new URLSearchParams(body);
    const basic = `Basic ${Buffer.from(`${clientId}:${privateClientSecret}`).toString("base64")}`;
    if (request.headers.authorization !== basic &&
        (form.get("client_id") !== clientId || form.get("client_secret") !== privateClientSecret)) {
      return json(response, { error: "invalid_client" }, 401);
    }
    const code = form.get("code");
    const grant = codes.get(code);
    codes.delete(code);
    const challenge = createHash("sha256").update(form.get("code_verifier") ?? "").digest("base64url");
    if (!grant || challenge !== grant.challenge || form.get("redirect_uri") !== callback ||
        form.get("grant_type") !== "authorization_code") {
      return json(response, { error: "invalid_grant" }, 400);
    }
    return json(response, {
      id_token: idToken(grant.nonce, grant.choice),
      access_token: choices ? randomBytes(2100).toString("base64url") : randomUUID(),
      token_type: "Bearer",
      expires_in: 3600,
    });
  }
  return json(response, { error: "not_found" }, 404);
});

server.listen(8443, "0.0.0.0");
