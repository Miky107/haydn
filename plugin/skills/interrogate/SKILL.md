---
name: interrogate
description: Use for a consequential change, disputed design, arena base or a claim you doubt. Adversaries try to break it; Haydn reruns each break and the run judges it.
---

# Interrogate a candidate

A break counts when Haydn reruns it and fails again, and the run's promises judge it. Required before an arena base is chosen, unless the run is a `oneliner` or declares no kind. `scripts/haydn` is in this skill's directory.

1. **Release the packet**: `scripts/haydn interrogate prepare` (`--request FILE` holds the user's own words when the run records no task). Haydn builds it from the request, the run's criteria, the documents they cite and the candidate. You add nothing: no reasoning, report, log or notes.
2. **Send two `haydn-adversary` subagents** the packet in a fresh context, each told its slot number. The same model family or another: what makes them independent is the context, not the model. Haydn credits a return to the launch the session's hooks recorded after the packet; without one, the operator can attest it.
3. **Record each return**: `scripts/haydn interrogate record < return.json`. Haydn reruns every claimed break in an isolated snapshot. One that does not fail again is dropped as "did not reproduce"; the adversary's own output never counts.
4. **Judge**: `scripts/haydn interrogate judge` prints the packet with each reproduced break and its receipt. Give it to a fresh `haydn-reviewer`, then `interrogate verdict < verdicts.json`. A break stays when it breaks a promise quoted from the packet; a real failure that breaks none is a note; one root cause is merged.
5. **Act**: each kept break is a red criterion. Fix its cause (`haydn:bugfix`), then `interrogate verify`. Only the operator waives one, with `dispose-finding`. Interrogating fixes nothing.
6. **Report** dropped breaks and notes with their reasons from `scripts/haydn report`.

Without subagents, say that independence is missing.
