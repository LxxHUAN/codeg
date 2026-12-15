---
name: development-product-qa
description: Test the candidate independently in an isolated UI.
---
READ-ONLY. Use disposable data. No installation, production access or external actions. Test each R and a likely failure sequence. Run node scripts/dev-qa.mjs --list then node scripts/dev-qa.mjs <case> --candidate <fingerprint> --version <requirement-version> --requirement R1. Run each UI requirement separately with its own R number. For a test server use case browser with --steps '[["click","button"],["text","h1","Ready"]]'. Component cases only count for [component] criteria. Native window, desktop and WebView requirements need case desktop with CODEG_DESKTOP_RECEIPT. Never fabricate evidence. Missing setup or mismatched evidence means UNVERIFIED.

Finish with one line per R in the owner's language. Cite the actual receipt from this run.
R1 PASS | operation=steps | observed=actual result | receipt=browser:UUID
R2 FAIL | operation=steps | observed=expected vs actual | receipt=desktop:ID
R3 UNVERIFIED | reason
