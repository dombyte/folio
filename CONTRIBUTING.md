# Contributing to Folio

Thank you for your interest. Folio is licensed under the Apache License, Version 2.0
([LICENSE](LICENSE), [NOTICE](NOTICE)).

## License of contributions

Everything you contribute is licensed under the Apache License 2.0, as its section 5 says: you
keep your copyright, and you grant everyone, the maintainer included, the rights the license
describes, including its patent license. There is no separate contributor agreement.

## Sign off your commits (DCO)

Every commit carries a sign-off certifying the
[Developer Certificate of Origin 1.1](https://developercertificate.org): you wrote the change or
otherwise have the right to submit it under the project's license. Sign off with `-s`:

```sh
git commit -s -m "fix(importer): accept semicolons in quoted fields"
```

This adds `Signed-off-by: Your Name <you@example.org>` matching the commit author. The `dco`
check (`.github/workflows/dco.yml`, `packaging/check-dco.sh`) fails a pull request with an
unsigned commit; `git rebase --signoff main` fixes existing ones. If you contribute for your
employer, make sure they allow it.

## Rules

- Read [AGENTS.md](AGENTS.md): architecture, UI rules, naming and commit format.
- Every new Rust file starts with the SPDX header:

  ```rust
  // SPDX-FileCopyrightText: 2026 dombyte
  // SPDX-License-Identifier: Apache-2.0
  ```

- Only dependencies under the licenses in `deny.toml` (permissive, or MPL-2.0); no GPL, LGPL or
  AGPL dependencies. After a dependency change run `make licenses` and commit
  `crates/app/assets/licenses.txt`.
- `make check` passes before you open the pull request. It needs cargo-deny and cargo-about;
  on Linux, building needs the fontconfig development package.
- Do not submit code you did not write unless its license allows it and you name its source and
  license in the pull request.
