<!-- SPDX-License-Identifier: Apache-2.0 -->
# Q-01 live sign-on qualification

Run from the repository root in PowerShell 7.4 or later with Docker Desktop
in Linux-container mode and Chromium or Edge. Reserve loopback port 4180.
The main pass uses verified TLS on the credential-bearing connections.
Both `Start` and `Dry` build the Matrix revision pinned in the Server commit
they build. The receipt records that Matrix revision.
Server and Matrix's unauthenticated operations listeners follow the
[transport boundary](integration.md#listeners). The short second pass keeps
the browser, proxy, Matrix listener, Lens and database on HTTPS or database
TLS. Only the two private hops into the plaintext Server listener change.

## Maintainer steps

1. **Register the application.** Create or reuse a single-tenant Entra Web
   application. Register `https://q01-console.localhost:4180/oauth2/callback`
   and the post-logout return URI `https://q01-console.localhost:4180/`.
   Create a client secret. Use authorization code with PKCE and the
   `openid email profile offline_access` scopes. The code exchange returns
   an ID token. Under **Token configuration → Add groups claim**, use group
   object IDs in the ID token. Select **Groups assigned to the application**
   (`ApplicationGroup`), or **Security groups** if group assignment is
   unavailable. App roles are supported by the product, but this
   qualification uses groups. A group overage
   reference grants no group access and has a separate refusal reason.
   [Entra redirect URIs](https://learn.microsoft.com/en-us/entra/identity-platform/reply-url),
   [Entra group claims](https://learn.microsoft.com/en-us/entra/identity-platform/optional-claims?tabs=appui),
   [Entra sign-out](https://learn.microsoft.com/en-us/entra/identity-platform/v2-protocols-oidc#send-a-sign-out-request)
2. **Assign the test people.** For `ApplicationGroup`, assign two security
   groups to the enterprise application. Put one test person directly in the
   management group, one in the viewer group and the third in neither.
   Allow the third person to complete
   Entra sign-in, assigning them directly to the application if required.
3. **Fill in the ignored environment file.** Verify
   `git check-ignore server/scratch/q01/.env`, create its parent directory
   and copy `server/q01/.env.example` there as `.env`. Fill in
   `Q01_TENANT_ID`, `Q01_CLIENT_ID`, `Q01_CLIENT_SECRET`,
   `Q01_MGMT_GROUP`, `Q01_VIEW_GROUP`, `Q01_COOKIE_SECRET` and
   `Q01_SIGN_OUT_URL`. Use 32 random bytes encoded as base64url for the
   cookie secret. In the example URL replace `<directory-tenant-id>`
   with the same tenant ID as `Q01_TENANT_ID`. Keep the encoded
   post-logout return URI. Use unquoted values and keep the file local.
4. **Start the main pass.** Run
   `pwsh -NoProfile -File server/q01/run.ps1 Start`. The runner uses DNS
   for the Entra hostname, including on IPv4-only Docker networks. No
   host pin is required. If a previous run used a manual Compose override,
   run `Stop` from that checkout before starting a fresh project. Import
   `server/scratch/q01/q01-live/ca.crt` into the current user's Trusted Root
   Certification Authorities store. Keep the imported certificate's
   thumbprint for cleanup. Open `https://q01-console.localhost:4180/admin`.
   The browser must report a trusted HTTPS connection.
5. **Sign in as management and run the Matrix action.** Open **Operators**
   and confirm the `mgmt` role. On **Overview**, confirm there is no plaintext
   banner and no TLS transport item under **Needs attention**. In DevTools
   confirm `__Host-munarium_console` and the proxy session cookie have
   **Secure** and the successful `/admin` response has
   `Strict-Transport-Security`. Open **Matrix →
   Sources → harbour-register**, review **Sync** and submit it. Follow
   **Matrix journal** from the result and its request ID link to **Console
   actions**. Confirm both rows show the same request ID and operator subject.
6. **Exercise viewer and unmapped sign-in.** Keep management open. Use two
   separate browser profiles for the viewer and the unmapped person. The
   viewer can open **Matrix → Sources → harbour-register** with no Sync
   action. The unmapped person completes Entra sign-in and sees Server's
   HTTP 403 with **This console has no applicable access rule for your sign-in.**
7. **Revoke and sign out.** In the management profile open **Console
   sessions**, review revocation of the viewer session, type the displayed
   session ID and submit. Reload the viewer's `/admin` twice. Confirm it
   shows **Session revoked** on both reloads. Choose **Sign in again** in the
   viewer profile to start a new authorization and restore access.
   Live run 2 qualified Entra sign-on and logout. The local rehearsal
   qualifies immediate re-sign-in and refusal after proxy refresh for both
   revocation and sign-out. No additional Entra run is required for these
   cases.
   In the management profile click **Sign out** and complete any Entra
   logout prompt. Confirm the return to `/` shows **Signed out**.
   In DevTools, confirm the proxy sign-out response expires all proxy
   session-cookie chunks. Reopen `/admin` and confirm Entra shows its sign-in
   screen or account picker. A silent return to the console fails the check.
8. **Run the main checks.** Run
   `pwsh -NoProfile -File server/q01/run.ps1 Check` and answer the
   observation prompts from steps 5–7. The checker also compares the two
   audit stores, verifies that the harbour-register CDC job completed, and
   exercises direct forwarded-header refusals and the
   labelled break-glass token sign-in over the private HTTPS listener.
9. **Start and check the upstream pass.** Run
   `pwsh -NoProfile -File server/q01/run.ps1 Upstream`. Use a fresh browser
   profile and sign in as management at the same URL. Open **Overview**,
   **Operators**, **Settings** and **Console sessions** and look for
   **TLS terminated upstream** on each page. Check the overview's
   **Needs attention** item, the cookie's **Secure** flag and
   `Strict-Transport-Security` on the successful `/admin` response.
   Run `pwsh -NoProfile -File server/q01/run.ps1 Check` and answer the
   upstream observation prompts.
10. **Record the result and clean up.** Copy the versions, image IDs and
    outcomes from `server/scratch/q01/live-main-receipt.md` and
    `server/scratch/q01/live-upstream-receipt.md` into the
    [receipt](q01-receipt.md). Leave account, tenant, domain, client and
    person identifiers out. Run
    `pwsh -NoProfile -File server/q01/run.ps1 Stop` and remove the specific
    CA imported in step 4 using its thumbprint.

## Local rehearsal

Run `pwsh -NoProfile -File server/q01/run.ps1 Rehearsal`. The script uses the
disposable S-19 HTTPS issuer with separate management, viewer and unmapped
identities and an extra group-overage case. The issuer keeps an SSO cookie,
issues ID tokens large enough to split the proxy session cookie, and clears
its SSO cookie at the end-session endpoint. The dry DNS fixture supplies a
working IPv4 address alongside 64 unreachable IPv6 addresses. The browser
checks repeated viewer reloads after revocation and clears every proxy
chunk at sign-out. It separately checks immediate deliberate sign-in
after each end with ID tokens whose `iat` and `nbf` are backdated five
minutes. With a five-second proxy refresh interval, it checks that
each ended browser state stays refused while re-entry is pending. It
also checks that ordinary sign-in in a fresh browser works after
deliberate re-entry. For refresh only,
the issuer advances its fixture clock so the replacement token's
backdated `iat` is still later than the session end. The CDC check waits for the worker,
whose fixture publication matches the source's projection and row policy.
The script runs both passes, writes
`server/scratch/q01/dry-receipt.md` and removes the Docker project and its
local source image tags. The issuer never starts in an Entra run. Heavy
build commands use the machine's PowerShell build gate.

The proxy forwards the signed ID token in `Authorization`. Forwarded
groups and access tokens confer no authority. If Server reports a stale
sign-in, follow **Sign in again** through `/oauth2/start?rd=` and revisit
the review before submitting an action. See the
[deployment guide](../../guides/console-proxy-sign-on.md).
