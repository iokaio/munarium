<!-- SPDX-License-Identifier: Apache-2.0 -->
# Console screenshots

The [browser tier](../../../../ui-smoke/README.md) produces the screenshots
listed in its [capture manifest](../../../../ui-smoke/captures.mjs). Files
ending in `1440x900.png` and `390x844.png` show the same page at desktop and
phone sizes. `overview-dark-1440x900.png` uses the browser's dark preference.
Files beginning with `plaintext-` show the transport notices from the
explicit opt-out variant.

With `-Interim`, the runner omits the full Needs attention page and its plaintext
variant (S-17), Matrix operation reviews (S-11), the author loop and its
apply review (S-12), and the collection and token-issue reviews (S-15).
Re-run the full tier after those units land to capture the remaining views
and refresh Overview, Collection and Token issue.
