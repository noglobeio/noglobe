# Licensing

Copyright 2026 the noglobe authors.

| Part | Licence |
|---|---|
| Server, command line tool, console and everything not listed below | [AGPL-3.0-only](LICENSE), or a commercial licence |
| Client libraries in `clients/`, also in their own repositories | [Apache-2.0](clients/js/LICENSE) |
| API description `docs/api/openapi.json` | [Apache-2.0](docs/api/LICENSE) |
| Documentation in `docs/` | [CC BY 4.0](docs/LICENSE) |

What follows explains this in plain words. The licence texts are what counts.

## Free under the AGPL

You may use noglobe for any purpose, also inside a company and for making money, on as
many servers as you like, without paying or asking.

- **Your applications are not affected.** A program that talks to noglobe over the S3 API
  or with one of the client libraries can have any licence.
- **If you change noglobe** and let others use your changed version, also only over a
  network, you must offer them its source code under the AGPL.
- **If you pass noglobe on**, changed or not, its source code must come with it or be
  offered.

## Commercial licence

For those who cannot or do not want to follow these conditions, for example to

- build noglobe into a product of their own that is not open source,
- offer a changed version as a service and keep the changes to themselves, or
- follow a company rule that does not allow the AGPL,

the same software is available under a commercial licence, on request also with support.
The program is the same: no feature is kept back from the open version.
[Open an issue](https://github.com/noglobeio/noglobe/issues/new?template=commercial.yml)
that says only that you are interested, without confidential details.

## The name

The licences cover the code, not the name "noglobe" and its logo. You may say that your
product works with noglobe. A changed version needs a different name, so that nobody
takes it for the original.

## Contributions

Contributors keep the copyright of their work and agree to the
[contributor agreement](CLA.md), which makes both licences possible.

## Software of others

Every package contains `THIRD-PARTY-LICENSES.txt` with the libraries in it and their
licences.
