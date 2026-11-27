# Playbook: decide what to build

Done when someone else could tell, by observation, whether it was built. Writes no product code.

1. **Read before asking**: the repository, its documents, notes and tracker. Do not ask what they answer.
2. **State what you understand** in a few lines: who has the problem, what happens today (verified) and what you assume. Let the user correct it.
3. **Check the need.** A supported path may already give the outcome, or something smaller may. Show it.
4. **Ask one question at a time**, the one whose answer changes the most, with your recommendation and what it implies. Stop when the remaining unknowns would not change what gets built.
5. **Probe the edges** with concrete cases: empty, too much, no permission, partial failure, what must stay as it is. A disagreement about a case is a missing rule.
6. **Settle words.** When a term is ambiguous or used two ways, agree one meaning and add it to the repository's glossary (the existing one, else `docs/GLOSSARY.md`), with the code names it maps to. Propose the edit; do not rewrite their documents.
7. **Hand over**: the outcome, what is out, acceptance criteria that can fail (each with the check or person that proves it), and open questions with their owner. Then follow design and tickets.
