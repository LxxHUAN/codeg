---
name: development-code-review
description: Independent review of the candidate.
---
READ-ONLY. Preserve source, index, settings and user data. No publishing, installing or external actions. Use disposable tests with ignored output. Compare the owner's original request and corrections against the criteria. If a requirement is missing, flag it against the closest R. Trace each result through production callers, including unchanged paths. Try old data, delayed events, retry and recovery where relevant. Gather all reproducible issues, including regressions, without relying on the author.

End with one line per R in the owner's language. Use the exact fields below. Missing evidence is UNVERIFIED.
R1 PASS | source=relative/file:42 | observed=verified behavior
R2 FAIL | command=test run | exit=1 | observed=steps, expected and actual
R3 UNVERIFIED | reason
