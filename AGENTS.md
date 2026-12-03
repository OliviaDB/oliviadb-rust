# Rules for AI contributors

These rules bind AI agents (and people) that change this repository.

1. Correctness comes only from outside OliviaDB: public documentation (cite the manual and
   section), PostgreSQL's behaviour, or a published paper or specification. Never write an
   expected value from what OliviaDB printed.
2. Close gaps, do not paper over them: an unsupported case fails with an error that names
   it; no zeros, no skipped statements, no swallowed errors.
3. A test for every fix, failing before and passing after; tests wait for observable
   state, never for a fixed sleep.
4. Clean room: no code, macros, copybooks or message tables of licensed products, not even
   paraphrased from memory.
5. No customer code or data in the repository.
6. Never create, enter or extract credentials; CI uses `GITHUB_TOKEN` only.
7. `./check.sh` green before a change is offered; commits signed off (`git commit -s`).
