# Changelog

## [0.64.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.63.0...arete-sdk-v0.64.0) (2026-12-03)


### Bug Fixes

* **cli:** answer oversized `a4 mcp` messages with an error and stop cancelled tool calls ([a9e2714](https://github.com/AreteA4/arete/commit/a9e2714d3f4d5133fc855b09afd22803a3c3d7e5))
* **cli:** exit 1 with JSON from auth whoami without a key; keep keys out of auth status ([0965eef](https://github.com/AreteA4/arete/commit/0965eef3b94e8a388a9c81c128a3242be5ecaa2b))
* **cli:** keep keys and API URL credentials out of auth errors ([b29f559](https://github.com/AreteA4/arete/commit/b29f55983e225e07b0066b6023079fbd863d96c0))
* **cli:** stop a cancelled `read_view`'s stream connection at once ([e4afd1b](https://github.com/AreteA4/arete/commit/e4afd1bda317eebc6b2a666af38f565ead08afae))

## [0.63.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.62.1...arete-sdk-v0.63.0) (2026-12-02)


### Features

* **rust-sdk:** let a ProgramBuilder authenticate hosted program reads with a caller's token source ([424d18b](https://github.com/AreteA4/arete/commit/424d18b07d58e7aebabf453ffcbe4d8e76730e73))
* **rust-sdk:** let a ProgramBuilder authenticate hosted program reads with a caller's token source ([190a9df](https://github.com/AreteA4/arete/commit/190a9dfd16bb9be979eabf5d382b0d1c1094aa3a))


### Bug Fixes

* **mcp:** stop reading stdin while replies wait on a stalled stdout ([#603](https://github.com/AreteA4/arete/issues/603)) ([b619b08](https://github.com/AreteA4/arete/commit/b619b08ccb1f3f6b79122e91fcd6328301bad4aa))
* **rust-sdk:** scope program read tokens to their binding and redact them in request debug output ([bbdd336](https://github.com/AreteA4/arete/commit/bbdd33690b7421c904e1209816068954634b6049))

## [0.62.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.62.0...arete-sdk-v0.62.1) (2026-11-26)


### Bug Fixes

* let a provided PDA address break a dependency cycle in the account resolvers ([52c37c0](https://github.com/AreteA4/arete/commit/52c37c092fe7d5427cdc0d8647ef5dacdf93da64))
* let a provided PDA address break a dependency cycle in the account resolvers ([37ad73a](https://github.com/AreteA4/arete/commit/37ad73a3f59534f4c2cc4981299b0a314f0e688e))

## [0.62.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.61.0...arete-sdk-v0.62.0) (2026-11-23)


### Features

* **rust-sdk:** let a hand-built ProgramBuilder use the dev environment switch ([73d1c70](https://github.com/AreteA4/arete/commit/73d1c7026aee4bb45baaf840a689657a447e3aa6))
* **rust-sdk:** let a hand-built ProgramBuilder use the dev environment switch ([f339a0c](https://github.com/AreteA4/arete/commit/f339a0c73f7570b7bbe88db9d6544221d3e80cc5))

## [0.61.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.60.0...arete-sdk-v0.61.0) (2026-11-22)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.60.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.59.0...arete-sdk-v0.60.0) (2026-11-21)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.59.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.58.0...arete-sdk-v0.59.0) (2026-11-21)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.58.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.57.0...arete-sdk-v0.58.0) (2026-11-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.57.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.56.0...arete-sdk-v0.57.0) (2026-11-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.56.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.55.2...arete-sdk-v0.56.0) (2026-11-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.55.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.55.1...arete-sdk-v0.55.2) (2026-11-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.55.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.55.0...arete-sdk-v0.55.1) (2026-11-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.55.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.54.1...arete-sdk-v0.55.0) (2026-11-12)


### Features

* **cli,mcp:** read programs and live views through a sandbox ([3ce731f](https://github.com/AreteA4/arete/commit/3ce731fb1a35580b185ffb035758d39fe1b1e7cc))
* **cli,mcp:** read programs and live views through a sandbox ([4a27d81](https://github.com/AreteA4/arete/commit/4a27d81911f40d636a30c7d9287298b53d969561))

## [0.54.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.54.0...arete-sdk-v0.54.1) (2026-11-10)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.54.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.53.1...arete-sdk-v0.54.0) (2026-11-10)


### Bug Fixes

* **cli:** distinguish ambiguous credential profiles from malformed credentials files ([ecf69ab](https://github.com/AreteA4/arete/commit/ecf69abb442ee2231b85c5390ac2be97726e9b86))
* **cli:** report ambiguous credential profiles instead of "Failed to parse credentials file" ([e19d9ff](https://github.com/AreteA4/arete/commit/e19d9ff595f82788380cb8b19551297d808d27b1))
* **credentials:** suggest --profile and the project file only in CLI errors ([8bbc506](https://github.com/AreteA4/arete/commit/8bbc506c21d9f616998bca2794868f27d6ad7721))

## [0.53.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.53.0...arete-sdk-v0.53.1) (2026-11-06)


### Bug Fixes

* **deps:** move TLS clients onto patched rustls-webpki and webpki-roots ([a38ffe5](https://github.com/AreteA4/arete/commit/a38ffe55e8c9514ce9d3b779d9269ac6973296fd))
* **deps:** move TLS clients onto patched rustls-webpki and webpki-roots ([4885e2b](https://github.com/AreteA4/arete/commit/4885e2b1fb616b3ce56ee9d151ffdc44166611f6))

## [0.53.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.52.0...arete-sdk-v0.53.0) (2026-11-05)


### Features

* **sdk:** account-field PDA seeds, build options in ops, dispatch module, trait-only build ([ec30c6a](https://github.com/AreteA4/arete/commit/ec30c6a5b4e8545f04c42fdd643d4190aced48de))
* **sdk:** account-field PDA seeds, build options in ops, dispatch module, trait-only build ([88c4a2c](https://github.com/AreteA4/arete/commit/88c4a2c29de5aaa859280769532b93887bab4ebb))

## [0.52.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.51.2...arete-sdk-v0.52.0) (2026-11-04)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.51.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.51.1...arete-sdk-v0.51.2) (2026-11-01)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.51.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.51.0...arete-sdk-v0.51.1) (2026-11-01)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.51.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.50.0...arete-sdk-v0.51.0) (2026-10-31)


### Features

* **rust-sdk:** honour the dev environment switch; ARETE_ENVIRONMENT in a4 ([92d1b7a](https://github.com/AreteA4/arete/commit/92d1b7ae3caab6e42e9a2baa071456d56996d343))
* **sdk:** offline SDKs name their read endpoint or say how to get one ([574f5f0](https://github.com/AreteA4/arete/commit/574f5f02ee7f42295ccbb627394753a011634e1b))

## [0.50.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.49.0...arete-sdk-v0.50.0) (2026-10-29)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.49.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.48.1...arete-sdk-v0.49.0) (2026-10-29)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.48.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.48.0...arete-sdk-v0.48.1) (2026-10-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.48.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.47.0...arete-sdk-v0.48.0) (2026-10-27)


### Bug Fixes

* **mcp:** send an ambient API key only to a trusted Arete API ([46c39cf](https://github.com/AreteA4/arete/commit/46c39cf418fd53accc981346060446696cbbf726))
* **mcp:** send an ambient API key only to a trusted Arete API ([e71cb1c](https://github.com/AreteA4/arete/commit/e71cb1c6c67026a24283ab4bfc6ce840d557de29))

## [0.47.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.46.0...arete-sdk-v0.47.0) (2026-10-26)


### Features

* **cli,mcp:** a4 squads reads and attaches account multisigs; dev add-proposer builds locally ([ed3e0d6](https://github.com/AreteA4/arete/commit/ed3e0d6ad7fe1968b9743ae9c864c9815d27ced8))
* **sdk:** account Squads client for TypeScript, Rust and Python ([ac660d0](https://github.com/AreteA4/arete/commit/ac660d059dc61897cb47947152be21dbbbe83cb1))
* **sdk:** Arete API credentials, a shared platform client and context.platform for extensions ([5460053](https://github.com/AreteA4/arete/commit/5460053a659ad0af9a10abbdae949e864b7ca956))
* **sdk:** list the instances a wallet relates to across pages ([13fbeeb](https://github.com/AreteA4/arete/commit/13fbeebdd904aa8eae056910db76b1ffe6a954d3))
* **sdk:** list the instances a wallet relates to across pages ([620af32](https://github.com/AreteA4/arete/commit/620af328edd5e4a6762698e32a69a6ead9b177a0))


### Bug Fixes

* **rust-sdk:** send account credentials only to trusted Arete API origins ([a3a23c1](https://github.com/AreteA4/arete/commit/a3a23c1c4e80b1bfc1f157abf5d0165e81a5a957))

## [0.46.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.45.0...arete-sdk-v0.46.0) (2026-10-24)


### ⚠ BREAKING CHANGES

* **protocol:** arete-protocol check and build refuse Squads steps whose multisig reads the instance, args, params or wallet. Declare the multisig as a resource and use resources.<name>.multisig.

### Features

* **protocol:** a Squads step's multisig comes from a resource ([b10b64f](https://github.com/AreteA4/arete/commit/b10b64f641edc7e193aae71d3a17eb4dec1bc9ad))

## [0.45.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.44.3...arete-sdk-v0.45.0) (2026-10-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.44.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.44.2...arete-sdk-v0.44.3) (2026-10-23)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.44.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.44.1...arete-sdk-v0.44.2) (2026-10-23)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.44.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.44.0...arete-sdk-v0.44.1) (2026-10-22)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.44.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.43.0...arete-sdk-v0.44.0) (2026-10-22)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.43.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.42.2...arete-sdk-v0.43.0) (2026-10-21)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.42.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.42.1...arete-sdk-v0.42.2) (2026-10-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.42.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.42.0...arete-sdk-v0.42.1) (2026-10-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.42.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.41.2...arete-sdk-v0.42.0) (2026-10-18)


### Features

* **hash:** add protocol artifact contracts and native builtin identities ([6eb21da](https://github.com/AreteA4/arete/commit/6eb21da937fc1a617112be4f0ca8898611a5f44c))
* **sdk:** add protocol clients across TypeScript React Rust and Python ([789f609](https://github.com/AreteA4/arete/commit/789f60907648de63668fa82a951d602444e44f77))
* **sdk:** protocol clients for TypeScript, React, Rust and Python ([e96c35c](https://github.com/AreteA4/arete/commit/e96c35c3bea7f2e960e958e41623e012b0a135af))


### Bug Fixes

* **idl:** keep length-prefixed string consumers compatible ([03a9470](https://github.com/AreteA4/arete/commit/03a94708aeea7e663b2d7cae44d9db45a081d0f5))
* **sdk:** isolate live handles capture files and metadata proofs ([8d4a3e8](https://github.com/AreteA4/arete/commit/8d4a3e898fa500b81ebe7275bcbd4e46cf363923))


### Dependencies

* The following workspace dependencies were updated
  * dependencies
    * arete-solana-contracts bumped from 0.2.0 to 0.3.0

## [0.41.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.41.1...arete-sdk-v0.41.2) (2026-10-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.41.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.41.0...arete-sdk-v0.41.1) (2026-10-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.41.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.40.0...arete-sdk-v0.41.0) (2026-10-12)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.40.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.39.0...arete-sdk-v0.40.0) (2026-10-12)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.39.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.38.0...arete-sdk-v0.39.0) (2026-10-11)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.38.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.37.0...arete-sdk-v0.38.0) (2026-10-11)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.37.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.36.0...arete-sdk-v0.37.0) (2026-10-11)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.36.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.35.0...arete-sdk-v0.36.0) (2026-10-11)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.35.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.34.0...arete-sdk-v0.35.0) (2026-10-10)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.34.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.33.0...arete-sdk-v0.34.0) (2026-10-10)


### Features

* **cli,mcp:** one-shot view reads and token-amount scale in schemas ([dbccc12](https://github.com/AreteA4/arete/commit/dbccc12d589c0b212291d97effdf196afe548a96))
* **sdk:** fall back to the a4 CLI login for server-side auth ([76d821d](https://github.com/AreteA4/arete/commit/76d821d150b1ea0c4d7349eb6a2f2c2552000bf6))
* **sdk:** fall back to the a4 CLI login for server-side auth ([6963931](https://github.com/AreteA4/arete/commit/696393133f7c7a377151c111e4f24610743d7140))


### Bug Fixes

* **sdk:** keep a4 login keys on the Arete API and tighten profile checks ([9a287b6](https://github.com/AreteA4/arete/commit/9a287b63017bb3a7415641360db8632e95ac34e0))
* **sdk:** scope the a4 login key restriction to its own auth config ([37fb91c](https://github.com/AreteA4/arete/commit/37fb91cd9dd6fc6d2567c166cb1f94e6dfb36874))
* **sdk:** stop the connection task when its first connection is abandoned ([5196a10](https://github.com/AreteA4/arete/commit/5196a10049624fec4e613ce97df302ef8d07fd6f))

## [0.33.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.32.0...arete-sdk-v0.33.0) (2026-10-09)


### Features

* **sdk:** add server-only secretKey auth ([61e6766](https://github.com/AreteA4/arete/commit/61e6766c59bd4bfcb0e7df23c53e5906b070d4ed))
* **sdk:** add server-only secretKey auth ([b65b5ff](https://github.com/AreteA4/arete/commit/b65b5ff0b2d119b9afbb08920c448c063928e82d))


### Bug Fixes

* **sdk:** validate keys in low-level constructors and hide credentials from repr ([d1293a9](https://github.com/AreteA4/arete/commit/d1293a9a5bb955dfc184416602f0baa5b1b7f3e2))

## [0.32.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.31.0...arete-sdk-v0.32.0) (2026-10-08)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.31.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.30.0...arete-sdk-v0.31.0) (2026-10-07)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.30.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.29.1...arete-sdk-v0.30.0) (2026-10-07)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.29.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.29.0...arete-sdk-v0.29.1) (2026-10-06)

### Dependencies

* Align all linked Arete packages at 0.29.1 after the hash dependency update.

## [0.29.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.28.0...arete-sdk-v0.29.0) (2026-10-05)


### Features

* Rust and Python SDK extensions with full TypeScript parity ([f70a9f4](https://github.com/AreteA4/arete/commit/f70a9f4a124182a3c9503f8c878c12cb641bc325))
* **rust-sdk:** add managed Solana discovery and contextual reads ([1292235](https://github.com/AreteA4/arete/commit/129223523593e98a038952f01151e5e0a9c3a3b9))
* **sdk:** add AreteError::InvalidInput for extension input errors ([80940be](https://github.com/AreteA4/arete/commit/80940be25518edcb3beb7cf45f7866fbb9515a5d))
* **sdk:** add BuiltInstruction::to_artifact for TypeScript instruction artifacts ([aca9316](https://github.com/AreteA4/arete/commit/aca9316aa63899214e17b0900c123a1ae28cba36))
* **sdk:** add keccak256, sha256 and base58 helpers ([2e36595](https://github.com/AreteA4/arete/commit/2e365951910cf502c0eceac6cd448b039bc708a0))
* **sdk:** add one-shot Rust view reads with query options ([67707e7](https://github.com/AreteA4/arete/commit/67707e764e29128ed79fda4ca392d37e121bdd25))
* **sdk:** carry signer material on Rust prepared transactions ([2909ece](https://github.com/AreteA4/arete/commit/2909ecea84bdbb0ec26bb3a12ff17bf58033beef))
* **sdk:** deserialize AmountInput from the TypeScript shapes ([41100db](https://github.com/AreteA4/arete/commit/41100db2de940c505da1f87bcd9d476b9c8d57f9))
* **sdk:** give Rust program extensions a ProgramContext ([ea1b0b8](https://github.com/AreteA4/arete/commit/ea1b0b8f20f1db4a3b90587b2b22f08704fdb5ad))
* **sdk:** serialize ChainClock as the TypeScript clock ([6a08283](https://github.com/AreteA4/arete/commit/6a08283b95b46ee90f73dd5a3ad1e8f4523c90f8))
* **solana:** add contextual reads, discovery, and account lifecycle support ([4dbffb7](https://github.com/AreteA4/arete/commit/4dbffb777db78fac5ff5b321b2b84d7e3e073eb9))


### Bug Fixes

* **codegen:** preserve positional enum payloads ([ce8ebe6](https://github.com/AreteA4/arete/commit/ce8ebe6adbe1e66bfc32b6ff155c25e2951ac9ab))
* **rust-sdk:** preserve transactions with unavailable metadata ([52e679b](https://github.com/AreteA4/arete/commit/52e679b8eb4816b27beb25aca3acf80b291ad3ac))
* **sdk:** fail Rust one-shot view reads that time out or cannot subscribe ([5f8d284](https://github.com/AreteA4/arete/commit/5f8d284193f8d75e8b70910fcb8fe37ca70b98a8))
* **sdk:** fill only wallet signers from the Rust build payer ([2880a17](https://github.com/AreteA4/arete/commit/2880a1742d047f5d69ff6613c0b7dc8f23da2565))
* **sdk:** honour an explicit address for every Rust instruction account ([51a1e52](https://github.com/AreteA4/arete/commit/51a1e52fc2d15552151456e03077d244d6f7a06c))
* **sdk:** report TypeScript's messages for invalid ATA seed addresses ([f697a95](https://github.com/AreteA4/arete/commit/f697a9576625b2f00b5230f709e8aff743011768))
* **sdk:** subscribe to readiness before checking it in one-shot view reads ([9c5930c](https://github.com/AreteA4/arete/commit/9c5930c75a81c97ebcb339f3fc0448ea6fd375b9))


### Dependencies

* The following workspace dependencies were updated
  * dependencies
    * arete-solana-contracts bumped from 0.1.0 to 0.2.0

## [0.28.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.27.0...arete-sdk-v0.28.0) (2026-09-30)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.27.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.26.0...arete-sdk-v0.27.0) (2026-09-29)


### Features

* isolate agent credentials and propagate recovery actions ([cf3716a](https://github.com/AreteA4/arete/commit/cf3716a5bb888a265b05e292bca4ae706844f893))

## [0.26.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.25.1...arete-sdk-v0.26.0) (2026-09-29)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.25.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.25.0...arete-sdk-v0.25.1) (2026-09-29)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.25.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.24.0...arete-sdk-v0.25.0) (2026-09-28)


### ⚠ BREAKING CHANGES

* **sdk:** ServerFrame::Subscribed gains a whole_entities field.
* **sdk:** attaching a different program under a key a stack already provides throws PROGRAM_KEY_CONFLICT.
* **sdk:** attaching a different program under a key a stack already provides raises ProgramKeyConflictError instead of keeping the stack's program with a warning.

### Features

* **cli:** attach program identity after the package extension ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** carry program SDKs in stacks ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** check runtime SDK compatibility ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** compose stacks from registry parts ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** explore one operation, a stack summary or selected views ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** make publishable key creation scriptable ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** report account readiness in a4 doctor and a4 explore ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** report requested, regenerated and shared dependencies on install ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** report the program SDK each program gets on a4 up ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **docs:** rank documentation search by query terms ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **interpreter:** let a consumer request a whole entity from the VM ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **mcp:** summarise explore results and look up one operation ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** add inspect-only wallet adapters ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** add testing helpers ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** drop patches for keys the Rust client does not hold ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** identify program SDKs by package release in Python ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** identify program SDKs by package release in Rust ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** identify program SDKs by package release in TypeScript ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** keep runtime extensions through object spread ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** order one key's frames by the server's version ([0b47eaf](https://github.com/AreteA4/arete/commit/0b47eafc0910c9006637a9759848a87203758c3b))
* **sdk:** publish the extension API version ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))


### Bug Fixes

* **cli:** check the extensionApi the registry reports for an extension ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** confine --env-file to the project and replace it atomically ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** keep locks from older a4 releases installable ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** keep the previous composition artifacts until the replacement lands ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** pin the program SDKs of locked composed parts ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **cli:** require an older lock to pin exactly the SDK extensions it generates ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **interpreter:** send a requested whole entity with the next batch ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **react:** peer-depend on @usearete/sdk ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** drop patches for keys the Python client does not hold ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** drop patches for keys the TypeScript client does not hold ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** keep a stack's program types when no programs are attached ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **sdk:** share a same-release program only when it reads the same way ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **server:** keep a resent entity's own position in recency order ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **server:** never serve partial entities and resend evicted entities whole ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **server:** rank entities without a sort value last ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **server:** replace a state subscriber's copy when a missed frame replaced the entity ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))
* **server:** tell created entities from changes instead of trusting eviction memory ([008860b](https://github.com/AreteA4/arete/commit/008860bf55884ba0222f6b6046c16b19337a37f4))

## [0.24.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.23.1...arete-sdk-v0.24.0) (2026-09-27)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.23.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.23.0...arete-sdk-v0.23.1) (2026-09-25)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.23.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.22.4...arete-sdk-v0.23.0) (2026-09-25)


### ⚠ BREAKING CHANGES

* **sdk:** in the Rust SDK, AuthErrorCode gains the StackVersionRetired and StackVersionUnknown variants, and AreteError::AuthRequestFailed gains a stack_version field. Exhaustive matches on AuthErrorCode, and patterns or constructors of AuthRequestFailed without `..`, need updating.

### Features

* **sdk:** name the served stack version when minting sessions ([aa06836](https://github.com/AreteA4/arete/commit/aa068362d434fb38f2998677fca763f3dba53714))
* **sdk:** name the served stack version when minting sessions ([b4d3587](https://github.com/AreteA4/arete/commit/b4d3587f6adb1cc1722537c572be6f779822c20a))


### Bug Fixes

* **sdk:** treat bare and pre-open stack version refusals as terminal ([24c9c42](https://github.com/AreteA4/arete/commit/24c9c4201c40f819f7f57f40fd539d12b181ac84))

## [0.22.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.22.3...arete-sdk-v0.22.4) (2026-09-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.22.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.22.2...arete-sdk-v0.22.3) (2026-09-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.22.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.22.1...arete-sdk-v0.22.2) (2026-09-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.22.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.22.0...arete-sdk-v0.22.1) (2026-09-23)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.22.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.21.0...arete-sdk-v0.22.0) (2026-09-22)


### Features

* **sdk:** expose replay cursors and fail closed on data gaps ([#243](https://github.com/AreteA4/arete/issues/243)) ([129919d](https://github.com/AreteA4/arete/commit/129919d28dbf7f87781fcc398e36059c0963c2fd))

## [0.21.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.20.4...arete-sdk-v0.21.0) (2026-09-21)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.20.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.20.3...arete-sdk-v0.20.4) (2026-09-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.20.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.20.2...arete-sdk-v0.20.3) (2026-09-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.20.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.20.1...arete-sdk-v0.20.2) (2026-09-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.20.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.20.0...arete-sdk-v0.20.1) (2026-09-17)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.20.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.19.1...arete-sdk-v0.20.0) (2026-09-16)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.19.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.19.0...arete-sdk-v0.19.1) (2026-09-16)


### Bug Fixes

* **sdk,cli:** let a client recognise a configured hosted suffix ([6becadc](https://github.com/AreteA4/arete/commit/6becadcb9ff89157087b80eb6ec76c05c37aa281))
* **sdk,cli:** let a client recognise a configured hosted suffix ([dbf7139](https://github.com/AreteA4/arete/commit/dbf7139585b481db87d8890e352047e6ab11e6cf))

## [0.19.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.18.0...arete-sdk-v0.19.0) (2026-09-15)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.18.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.17.0...arete-sdk-v0.18.0) (2026-09-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.17.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.16.0...arete-sdk-v0.17.0) (2026-09-10)


### Features

* **sdk:** provide an optional Rust Solana transaction adapter ([#200](https://github.com/AreteA4/arete/issues/200)) ([d92d8f3](https://github.com/AreteA4/arete/commit/d92d8f34f361672de53e09c4ec8a4a941a7ec173))

## [0.16.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.15.0...arete-sdk-v0.16.0) (2026-09-09)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.15.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.14.0...arete-sdk-v0.15.0) (2026-09-09)


### ⚠ BREAKING CHANGES

* **sdk:** public Rust structs gain fields (SendOptions transaction_version/resources, TransactionSimulationResult loaded_accounts_data_size), so struct-literal construction without ..Default::default() no longer compiles. The TypeScript adapter interfaces require supportedTransactionVersions, and resource keys that previously passed through the SendOptions index signature untouched are now typed and validated.

### Features

* **sdk:** preserve simulation budgets and define the V1 option contract ([#198](https://github.com/AreteA4/arete/issues/198)) ([38d9537](https://github.com/AreteA4/arete/commit/38d9537f77a37a7ffa89b9f23ba08da641e8fe99))
* **server:** add the getTransaction and getSignaturesForAddress inspection routes ([#194](https://github.com/AreteA4/arete/issues/194)) ([7eec1ec](https://github.com/AreteA4/arete/commit/7eec1ecde2148fc1987f6461f0eb2256c0c2e4a8))

## [0.14.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.13.0...arete-sdk-v0.14.0) (2026-09-06)


### Bug Fixes

* **interpreter:** emit the linked Arete SDK version in generated crates ([b8b9a70](https://github.com/AreteA4/arete/commit/b8b9a705019d73ea59b989697e895af984ba0588))
* **interpreter:** emit the linked Arete SDK version in generated crates ([8ce80ae](https://github.com/AreteA4/arete/commit/8ce80aefcb0ae425ce60058b318712eda221a85d))

## [0.13.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.12.0...arete-sdk-v0.13.0) (2026-09-03)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.12.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.11.0...arete-sdk-v0.12.0) (2026-09-02)


### Features

* **cli:** add Arete project manifest dependencies ([729dd97](https://github.com/AreteA4/arete/commit/729dd97284335f4879a65eace78f98e69cc9fd18))

## [0.11.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.10.0...arete-sdk-v0.11.0) (2026-09-01)


### ⚠ BREAKING CHANGES

* implementors of the public `TransactionTransport` trait must add `signature_statuses`, and exhaustive matches on `TransactionError` must handle `InvalidRequest`.

### Features

* batch signature statuses on the transaction surface ([#171](https://github.com/AreteA4/arete/issues/171)) ([14ce4e4](https://github.com/AreteA4/arete/commit/14ce4e49ed96245590ad33fa5cb1c48cba191fa3))
* expose the curated knowledge layer via CLI, MCP, and operation brands ([3a6bc01](https://github.com/AreteA4/arete/commit/3a6bc01a6ce78f66609573656db3344a123b3e44))
* support u64-length-prefixed sequences in IDL types ([#168](https://github.com/AreteA4/arete/issues/168)) ([a37f07a](https://github.com/AreteA4/arete/commit/a37f07a662f9d6e04afb97aa906174582b5d825c))


### Bug Fixes

* **interpreter:** encode tuple arguments across runtimes ([67e273b](https://github.com/AreteA4/arete/commit/67e273bf6e730533c36984f86cbd0afa56e46b6a))

## [0.10.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.9.1...arete-sdk-v0.10.0) (2026-08-22)


### Features

* account session policy claims and runtime account limits ([f360a63](https://github.com/AreteA4/arete/commit/f360a63238237531ab521ebdc4a6fc98f3ed4d00))

## [0.9.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.9.0...arete-sdk-v0.9.1) (2026-08-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.9.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.8.2...arete-sdk-v0.9.0) (2026-08-18)


### Features

* **sdk:** auto-wire managed Solana gateway transports ([ccab1b0](https://github.com/AreteA4/arete/commit/ccab1b0e1d011ef582918cbd789710538683bc99))


### Bug Fixes

* wire managed gateways and stabilize ORE entropy routing ([55b50bb](https://github.com/AreteA4/arete/commit/55b50bb15e92d2d2dbabc8dddb4fed835e4c8e15))

## [0.8.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.8.1...arete-sdk-v0.8.2) (2026-08-17)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.8.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.8.0...arete-sdk-v0.8.1) (2026-08-16)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.8.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.7.2...arete-sdk-v0.8.0) (2026-08-16)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.7.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.7.1...arete-sdk-v0.7.2) (2026-08-15)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.7.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.7.0...arete-sdk-v0.7.1) (2026-08-15)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.7.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.0...arete-sdk-v0.7.0) (2026-08-14)


### Bug Fixes

* preserve hosted read descriptors in Rust and Python SDKs ([e317b27](https://github.com/AreteA4/arete/commit/e317b27035c5e6992475c80316151a0de385a2a2))
* preserve hosted read descriptors in Rust and Python SDKs ([94f9f80](https://github.com/AreteA4/arete/commit/94f9f801ad54f5cb0710f4cabf0eb244d576ad02))

## [0.6.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.0...arete-sdk-v0.6.0) (2026-08-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.1...arete-sdk-v0.5.0) (2026-08-12)


### Features

* add Rust SDK program execution parity ([128df06](https://github.com/AreteA4/arete/commit/128df064631a8fe640dfb67bb56ea9fe767ba06a))
* align Rust SDK with program execution APIs ([56361f8](https://github.com/AreteA4/arete/commit/56361f890eb91b76df5b26a85ad857238a569280))
* generate Python SDKs and align cross-language workflows ([e12471b](https://github.com/AreteA4/arete/commit/e12471b0ef149cd80c4d2b6fcd6c6530803d998f))
* generate Python SDKs and align cross-language workflows ([ed7938b](https://github.com/AreteA4/arete/commit/ed7938b18c519214c471015cb11e20cd7ab2f319))


### Bug Fixes

* guard the Rust store against stale live frames ([2b5902f](https://github.com/AreteA4/arete/commit/2b5902f5c18678801794d0f995e0b4a5ea7399d8))
* keep generated SDK artifacts reproducible ([b29c9b8](https://github.com/AreteA4/arete/commit/b29c9b89bf9f883685105291e6bb3417a740f56d))
* preserve hosted auth context in sessions ([d5addf7](https://github.com/AreteA4/arete/commit/d5addf75ae4c79c4a1eaaba59fbc9f538b981978))

## [0.4.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.0...arete-sdk-v0.4.1) (2026-08-02)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.4.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.0...arete-sdk-v0.4.0) (2026-07-31)


### Features

* introduce the versioned public artifact model ([9c6777a](https://github.com/AreteA4/arete/commit/9c6777a3fe1703cc7491b56afaaac0bc5940b321))

## [0.3.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.0...arete-sdk-v0.3.0) (2026-07-22)


### Features

* add Rust SDK protocol v2 subscriptions ([79afc67](https://github.com/AreteA4/arete/commit/79afc677e32658a675f2512312dac81a36b37031))
* add WebSocket v2 and reactive ORE stack workflows ([ce37702](https://github.com/AreteA4/arete/commit/ce3770249a0899dd0be37f47cac2deeaa4e58511))

## [0.2.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.5...arete-sdk-v0.2.0) (2026-07-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.1.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.4...arete-sdk-v0.1.5) (2026-06-18)


### Features

* preserve richer IDL metadata in stack specs ([5c42827](https://github.com/AreteA4/arete/commit/5c42827bfcb19e32a1a99a19882c42e89733eaf0))


### Bug Fixes

* **arete-a4-sdk:** stabilize auth_lifecycle test against CI clock skew ([5de9ce7](https://github.com/AreteA4/arete/commit/5de9ce770670d9432ec73cd702bb0d7d3212fc5a))

## [0.1.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.3...arete-sdk-v0.1.4) (2026-06-17)


### Features

* support Codama root-node IDLs and variable discriminators ([1ffcf84](https://github.com/AreteA4/arete/commit/1ffcf84e23363b06d83f07a22bf5b85e7d45b1f0))

## [0.1.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.2...arete-sdk-v0.1.3) (2026-05-30)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.1.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.1...arete-sdk-v0.1.2) (2026-05-22)


### Features

* **sdk:** add handshake_header builder for WS upgrade headers ([#107](https://github.com/AreteA4/arete/issues/107)) ([858cb90](https://github.com/AreteA4/arete/commit/858cb90a20de039ad54fd0a0aef86d7993c7574b))

## [0.1.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.0...arete-sdk-v0.1.1) (2026-04-30)


### Bug Fixes

* **arete-a4-sdk:** use renamed crate in auth_lifecycle test ([cc0789e](https://github.com/AreteA4/arete/commit/cc0789e50ebb1c8f03f2e693ccc94299b8c387a6))

## [0.1.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.0.1...arete-sdk-v0.1.0) (2026-04-21)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.9](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.8...arete-sdk-v0.6.9) (2026-04-15)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.8](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.7...arete-sdk-v0.6.8) (2026-04-05)


### Features

* Add api_key() alias for server-side authentication in Rust and Python SDKs ([6b25f83](https://github.com/AreteA4/arete/commit/6b25f839b9cb9c640bc23bddbf13f0c742a88b5d))

## [0.6.7](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.6...arete-sdk-v0.6.7) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.6](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.5...arete-sdk-v0.6.6) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.4...arete-sdk-v0.6.5) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.3...arete-sdk-v0.6.4) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.2...arete-sdk-v0.6.3) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.1...arete-sdk-v0.6.2) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.6.0...arete-sdk-v0.6.1) (2026-04-05)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.6.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.10...arete-sdk-v0.6.0) (2026-04-04)


### ⚠ BREAKING CHANGES

* Authentication system with WebSocket integration, SSR support, and security enhancements
* Merge pull request #75 from AreteA4/auth

### Features

* Authentication system with WebSocket integration, SSR support, and security enhancements ([d9b90f9](https://github.com/AreteA4/arete/commit/d9b90f9bbae6cf3a70273c7fc30230cdb58198df))
* improve SDK auth recovery for websocket connections ([193e442](https://github.com/AreteA4/arete/commit/193e442666aa1cc992c8ee364bbd11175ef7128a))
* Make snapshots optional with cursor-based filtering ([46be9aa](https://github.com/AreteA4/arete/commit/46be9aa235d28a5c1ebe3f32ca94068ada9b245f))
* Merge pull request [#75](https://github.com/AreteA4/arete/issues/75) from AreteA4/auth ([d9b90f9](https://github.com/AreteA4/arete/commit/d9b90f9bbae6cf3a70273c7fc30230cdb58198df))
* **rust-sdk:** Support optional snapshots and cursor-based resume ([9c5fcc0](https://github.com/AreteA4/arete/commit/9c5fcc0a063f8696277bb190ab4fa14e9e0f8e73))
* **sdk:** Add builder methods and React hooks for new subscription options ([1f7f95b](https://github.com/AreteA4/arete/commit/1f7f95be29e70391c74cec425ee2badd1f87e0bc))


### Bug Fixes

* add camelCase serde rename to Subscription struct ([522d7ae](https://github.com/AreteA4/arete/commit/522d7ae2b3d77bbd8cbd9c3ca92764138c826e9c))
* resolve clippy warnings in SDK and server ([ee68b63](https://github.com/AreteA4/arete/commit/ee68b63aaaf24228114dac6afcb78cb01ae92c25))
* **rust-sdk:** Wire up new subscription fields through stream layer ([8f4fba0](https://github.com/AreteA4/arete/commit/8f4fba016c6a530d6462b4711b19acc1ca670452))

## [0.5.10](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.9...arete-sdk-v0.5.10) (2026-03-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.9](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.6...arete-sdk-v0.5.9) (2026-03-19)


### Bug Fixes

* generate correct deserializers for i32/u32 fields ([86438e2](https://github.com/AreteA4/arete/commit/86438e22d3b8bb228a5a9485079211f92b000087))
* handle u64 integer precision loss across Rust-JS boundary ([e96e7fa](https://github.com/AreteA4/arete/commit/e96e7fa7172f520bd7ee88ed7582eda899c9f65b))
* handle u64 integer precision loss across Rust-JS boundary ([c3a3c69](https://github.com/AreteA4/arete/commit/c3a3c69587d9e6215aa5dfe4102739eef0ba8662))
* harden serde_utils integer deserialization and add missing i64 vec deserializers ([4afc52e](https://github.com/AreteA4/arete/commit/4afc52ee97020988cf8492c1c4922adc1db5a16c))

## [0.5.6](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.5...arete-sdk-v0.5.6) (2026-03-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.4...arete-sdk-v0.5.5) (2026-03-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.3...arete-sdk-v0.5.4) (2026-03-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.2...arete-sdk-v0.5.3) (2026-02-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.1...arete-sdk-v0.5.2) (2026-02-07)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.5.0...arete-sdk-v0.5.1) (2026-02-06)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.5.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.3...arete-sdk-v0.5.0) (2026-02-06)


### ⚠ BREAKING CHANGES

* Wire protocol simplified - list frames no longer wrap data in {id, order, item}. Data is now sent directly.

### Features

* add append hints to frame protocol for granular array updates ([ce2213f](https://github.com/AreteA4/arete/commit/ce2213fc5a2c242cb4833ab417ff3d71f918812f))
* add gzip compression for large WebSocket payloads ([cb694e9](https://github.com/AreteA4/arete/commit/cb694e9ef74ff99345e5f054820207f743d55e1d))
* add unified Views API to Rust SDK ([97afb97](https://github.com/AreteA4/arete/commit/97afb97f1f9d21030ba400fef5a7727d674a93e0))
* implement proper unsubscribe support across server and all SDKs ([81118cb](https://github.com/AreteA4/arete/commit/81118cb103720bdf8424cb71aab63d24d26e434c))
* Refactor API with Entity trait and connection management ([d5c010c](https://github.com/AreteA4/arete/commit/d5c010ca96e5a125943f742af424e2693e2afe47))
* **rust-sdk:** add deep merge for patches and expose raw patch data ([000f2a2](https://github.com/AreteA4/arete/commit/000f2a2092872aca689e0c00b17f069704f506f6))
* **rust-sdk:** add lazy streams with chainable filter/map operators ([e7fd71a](https://github.com/AreteA4/arete/commit/e7fd71a1a430a6e28db77fa79942c27aba29bf28))
* **rust-sdk:** add prelude module, rich updates, batch key watching, and DX improvements ([ac8d513](https://github.com/AreteA4/arete/commit/ac8d513b234544c165a24def685533c9cc31f8be))
* **sdk:** add configurable store size limits with LRU eviction ([3e91148](https://github.com/AreteA4/arete/commit/3e91148b68c02b97da60dc9d12f1a45369895e7d))
* **sdk:** add snapshot frame support for batched initial data ([bf7cafe](https://github.com/AreteA4/arete/commit/bf7cafe9bcd0b8f255cd710b622d412476acb6a9))
* **sdk:** add sorted view support with server-side subscribed frame ([1a7d83f](https://github.com/AreteA4/arete/commit/1a7d83fe4000c26d282f2df9ce95f9d79414014d))
* **sdk:** add take/skip subscription filtering to Rust SDK ([8b55dad](https://github.com/AreteA4/arete/commit/8b55dad1615db82346eb60aec6990e2dd4ed1359))


### Bug Fixes

* Add arete-sdk to CI ([e5f3f4c](https://github.com/AreteA4/arete/commit/e5f3f4c7ac144000683297ec79efd946bf626b07))
* Broken streams after naming refactor ([64437b4](https://github.com/AreteA4/arete/commit/64437b4d80c3b2ec68468ce11bbeaab49678aa8b))
* Extract entity name from view path and unwrap item data ([289ce66](https://github.com/AreteA4/arete/commit/289ce667c1f28bd67c8179e7113c130a347d7f2a))
* remove deprecated kv mode from SDKs and documentation ([2097af0](https://github.com/AreteA4/arete/commit/2097af05165eed4a7d9b6ef4ede1b5722ab90215))
* **sdk:** derive Clone for ViewBuilder ([5212150](https://github.com/AreteA4/arete/commit/5212150c6386ec07d078ea49085290054fee6973))
* **sdk:** respect sort order for string fields in Rust SDK ([75f49b0](https://github.com/AreteA4/arete/commit/75f49b041f26bb1771bc688f9215fe740fac77b0))
* **sdk:** subscribe to broadcast before server subscription ([0ecb0f1](https://github.com/AreteA4/arete/commit/0ecb0f139032bf241225a0a3c6a8f63a6a0833e1))
* update SDKs to detect and decompress raw gzip binary frames ([2441b54](https://github.com/AreteA4/arete/commit/2441b54e7f3dbf53cea428e0aa6bcd81b9a06e60))
* Use BroadcastStream for proper async polling ([9dbbc42](https://github.com/AreteA4/arete/commit/9dbbc4251d788d889adcbdb31f4e22987b48e05b))


### Code Refactoring

* remove Mode::Kv and simplify websocket frame structure ([f1a2b81](https://github.com/AreteA4/arete/commit/f1a2b81f24eeda9a81b5fc0738ef78a5741b687b))

## [0.4.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.2...arete-sdk-v0.4.3) (2026-02-03)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.4.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.1...arete-sdk-v0.4.2) (2026-02-01)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.4.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.4.0...arete-sdk-v0.4.1) (2026-02-01)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.4.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.15...arete-sdk-v0.4.0) (2026-01-31)


### ⚠ BREAKING CHANGES

* Wire protocol simplified - list frames no longer wrap data in {id, order, item}. Data is now sent directly.

### Features

* add append hints to frame protocol for granular array updates ([ce2213f](https://github.com/AreteA4/arete/commit/ce2213fc5a2c242cb4833ab417ff3d71f918812f))
* add gzip compression for large WebSocket payloads ([cb694e9](https://github.com/AreteA4/arete/commit/cb694e9ef74ff99345e5f054820207f743d55e1d))
* add unified Views API to Rust SDK ([97afb97](https://github.com/AreteA4/arete/commit/97afb97f1f9d21030ba400fef5a7727d674a93e0))
* implement proper unsubscribe support across server and all SDKs ([81118cb](https://github.com/AreteA4/arete/commit/81118cb103720bdf8424cb71aab63d24d26e434c))
* Refactor API with Entity trait and connection management ([d5c010c](https://github.com/AreteA4/arete/commit/d5c010ca96e5a125943f742af424e2693e2afe47))
* **rust-sdk:** add deep merge for patches and expose raw patch data ([000f2a2](https://github.com/AreteA4/arete/commit/000f2a2092872aca689e0c00b17f069704f506f6))
* **rust-sdk:** add lazy streams with chainable filter/map operators ([e7fd71a](https://github.com/AreteA4/arete/commit/e7fd71a1a430a6e28db77fa79942c27aba29bf28))
* **rust-sdk:** add prelude module, rich updates, batch key watching, and DX improvements ([ac8d513](https://github.com/AreteA4/arete/commit/ac8d513b234544c165a24def685533c9cc31f8be))
* **sdk:** add configurable store size limits with LRU eviction ([3e91148](https://github.com/AreteA4/arete/commit/3e91148b68c02b97da60dc9d12f1a45369895e7d))
* **sdk:** add snapshot frame support for batched initial data ([bf7cafe](https://github.com/AreteA4/arete/commit/bf7cafe9bcd0b8f255cd710b622d412476acb6a9))
* **sdk:** add sorted view support with server-side subscribed frame ([1a7d83f](https://github.com/AreteA4/arete/commit/1a7d83fe4000c26d282f2df9ce95f9d79414014d))
* **sdk:** add take/skip subscription filtering to Rust SDK ([8b55dad](https://github.com/AreteA4/arete/commit/8b55dad1615db82346eb60aec6990e2dd4ed1359))


### Bug Fixes

* Add arete-sdk to CI ([e5f3f4c](https://github.com/AreteA4/arete/commit/e5f3f4c7ac144000683297ec79efd946bf626b07))
* Broken streams after naming refactor ([64437b4](https://github.com/AreteA4/arete/commit/64437b4d80c3b2ec68468ce11bbeaab49678aa8b))
* Extract entity name from view path and unwrap item data ([289ce66](https://github.com/AreteA4/arete/commit/289ce667c1f28bd67c8179e7113c130a347d7f2a))
* remove deprecated kv mode from SDKs and documentation ([2097af0](https://github.com/AreteA4/arete/commit/2097af05165eed4a7d9b6ef4ede1b5722ab90215))
* **sdk:** respect sort order for string fields in Rust SDK ([75f49b0](https://github.com/AreteA4/arete/commit/75f49b041f26bb1771bc688f9215fe740fac77b0))
* **sdk:** subscribe to broadcast before server subscription ([0ecb0f1](https://github.com/AreteA4/arete/commit/0ecb0f139032bf241225a0a3c6a8f63a6a0833e1))
* update SDKs to detect and decompress raw gzip binary frames ([2441b54](https://github.com/AreteA4/arete/commit/2441b54e7f3dbf53cea428e0aa6bcd81b9a06e60))
* Use BroadcastStream for proper async polling ([9dbbc42](https://github.com/AreteA4/arete/commit/9dbbc4251d788d889adcbdb31f4e22987b48e05b))


### Code Refactoring

* remove Mode::Kv and simplify websocket frame structure ([f1a2b81](https://github.com/AreteA4/arete/commit/f1a2b81f24eeda9a81b5fc0738ef78a5741b687b))

## [0.3.15](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.14...arete-sdk-v0.3.15) (2026-01-31)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.14](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.13...arete-sdk-v0.3.14) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.13](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.12...arete-sdk-v0.3.13) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.12](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.11...arete-sdk-v0.3.12) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.11](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.10...arete-sdk-v0.3.11) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.10](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.9...arete-sdk-v0.3.10) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.9](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.8...arete-sdk-v0.3.9) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.8](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.7...arete-sdk-v0.3.8) (2026-01-28)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.7](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.6...arete-sdk-v0.3.7) (2026-01-26)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.6](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.5...arete-sdk-v0.3.6) (2026-01-26)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.4...arete-sdk-v0.3.5) (2026-01-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.3...arete-sdk-v0.3.4) (2026-01-24)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.2...arete-sdk-v0.3.3) (2026-01-23)


### Features

* add unified Views API to Rust SDK ([97afb97](https://github.com/AreteA4/arete/commit/97afb97f1f9d21030ba400fef5a7727d674a93e0))
* **sdk:** add sorted view support with server-side subscribed frame ([1a7d83f](https://github.com/AreteA4/arete/commit/1a7d83fe4000c26d282f2df9ce95f9d79414014d))
* **sdk:** add take/skip subscription filtering to Rust SDK ([8b55dad](https://github.com/AreteA4/arete/commit/8b55dad1615db82346eb60aec6990e2dd4ed1359))


### Bug Fixes

* **sdk:** respect sort order for string fields in Rust SDK ([75f49b0](https://github.com/AreteA4/arete/commit/75f49b041f26bb1771bc688f9215fe740fac77b0))
* **sdk:** subscribe to broadcast before server subscription ([0ecb0f1](https://github.com/AreteA4/arete/commit/0ecb0f139032bf241225a0a3c6a8f63a6a0833e1))

## [0.3.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.1...arete-sdk-v0.3.2) (2026-01-20)


### Bug Fixes

* update SDKs to detect and decompress raw gzip binary frames ([2441b54](https://github.com/AreteA4/arete/commit/2441b54e7f3dbf53cea428e0aa6bcd81b9a06e60))

## [0.3.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.3.0...arete-sdk-v0.3.1) (2026-01-20)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.3.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.5...arete-sdk-v0.3.0) (2026-01-20)


### Features

* add gzip compression for large WebSocket payloads ([cb694e9](https://github.com/AreteA4/arete/commit/cb694e9ef74ff99345e5f054820207f743d55e1d))

## [0.2.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.4...arete-sdk-v0.2.5) (2026-01-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.2.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.3...arete-sdk-v0.2.4) (2026-01-19)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.2.3](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.2...arete-sdk-v0.2.3) (2026-01-18)


### Features

* add append hints to frame protocol for granular array updates ([ce2213f](https://github.com/AreteA4/arete/commit/ce2213fc5a2c242cb4833ab417ff3d71f918812f))
* implement proper unsubscribe support across server and all SDKs ([81118cb](https://github.com/AreteA4/arete/commit/81118cb103720bdf8424cb71aab63d24d26e434c))
* **sdk:** add configurable store size limits with LRU eviction ([3e91148](https://github.com/AreteA4/arete/commit/3e91148b68c02b97da60dc9d12f1a45369895e7d))
* **sdk:** add snapshot frame support for batched initial data ([bf7cafe](https://github.com/AreteA4/arete/commit/bf7cafe9bcd0b8f255cd710b622d412476acb6a9))

## [0.2.2](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.1...arete-sdk-v0.2.2) (2026-01-16)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.2.1](https://github.com/AreteA4/arete/compare/arete-sdk-v0.2.0...arete-sdk-v0.2.1) (2026-01-16)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.2.0](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.11...arete-sdk-v0.2.0) (2026-01-15)


### ⚠ BREAKING CHANGES

* Wire protocol simplified - list frames no longer wrap data in {id, order, item}. Data is now sent directly.

### Features

* **rust-sdk:** add deep merge for patches and expose raw patch data ([000f2a2](https://github.com/AreteA4/arete/commit/000f2a2092872aca689e0c00b17f069704f506f6))
* **rust-sdk:** add lazy streams with chainable filter/map operators ([e7fd71a](https://github.com/AreteA4/arete/commit/e7fd71a1a430a6e28db77fa79942c27aba29bf28))
* **rust-sdk:** add prelude module, rich updates, batch key watching, and DX improvements ([ac8d513](https://github.com/AreteA4/arete/commit/ac8d513b234544c165a24def685533c9cc31f8be))


### Bug Fixes

* remove deprecated kv mode from SDKs and documentation ([2097af0](https://github.com/AreteA4/arete/commit/2097af05165eed4a7d9b6ef4ede1b5722ab90215))


### Code Refactoring

* remove Mode::Kv and simplify websocket frame structure ([f1a2b81](https://github.com/AreteA4/arete/commit/f1a2b81f24eeda9a81b5fc0738ef78a5741b687b))

## [0.1.11](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.10...arete-sdk-v0.1.11) (2026-01-14)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.1.10](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.9...arete-sdk-v0.1.10) (2026-01-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.1.9](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.8...arete-sdk-v0.1.9) (2026-01-13)


### Miscellaneous Chores

* **arete-sdk:** Synchronize arete versions

## [0.1.8](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.6...arete-sdk-v0.1.8) (2026-01-13)


### Features

* Refactor API with Entity trait and connection management ([d5c010c](https://github.com/AreteA4/arete/commit/d5c010ca96e5a125943f742af424e2693e2afe47))


### Bug Fixes

* Add arete-sdk to CI ([e5f3f4c](https://github.com/AreteA4/arete/commit/e5f3f4c7ac144000683297ec79efd946bf626b07))
* Broken streams after naming refactor ([64437b4](https://github.com/AreteA4/arete/commit/64437b4d80c3b2ec68468ce11bbeaab49678aa8b))
* Extract entity name from view path and unwrap item data ([289ce66](https://github.com/AreteA4/arete/commit/289ce667c1f28bd67c8179e7113c130a347d7f2a))
* Use BroadcastStream for proper async polling ([9dbbc42](https://github.com/AreteA4/arete/commit/9dbbc4251d788d889adcbdb31f4e22987b48e05b))

## [0.1.6](https://github.com/AreteA4/arete/compare/v0.1.5...v0.1.6) (2026-01-13)


### Features

* Refactor API with Entity trait and connection management ([d5c010c](https://github.com/AreteA4/arete/commit/d5c010ca96e5a125943f742af424e2693e2afe47))


### Bug Fixes

* Add arete-sdk to CI ([e5f3f4c](https://github.com/AreteA4/arete/commit/e5f3f4c7ac144000683297ec79efd946bf626b07))
* Broken streams after naming refactor ([64437b4](https://github.com/AreteA4/arete/commit/64437b4d80c3b2ec68468ce11bbeaab49678aa8b))
* Extract entity name from view path and unwrap item data ([289ce66](https://github.com/AreteA4/arete/commit/289ce667c1f28bd67c8179e7113c130a347d7f2a))
* Use BroadcastStream for proper async polling ([9dbbc42](https://github.com/AreteA4/arete/commit/9dbbc4251d788d889adcbdb31f4e22987b48e05b))

## [0.1.5](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.4...arete-sdk-v0.1.5) (2026-01-09)


### Bug Fixes

* Broken streams after naming refactor ([64437b4](https://github.com/AreteA4/arete/commit/64437b4d80c3b2ec68468ce11bbeaab49678aa8b))

## [0.1.4](https://github.com/AreteA4/arete/compare/arete-sdk-v0.1.2...arete-sdk-v0.1.4) (2026-01-09)


### Bug Fixes

* Add arete-sdk to CI ([e5f3f4c](https://github.com/AreteA4/arete/commit/e5f3f4c7ac144000683297ec79efd946bf626b07))
