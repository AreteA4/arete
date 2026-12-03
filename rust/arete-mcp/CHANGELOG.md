# Changelog

## [0.64.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.63.0...arete-mcp-v0.64.0) (2026-12-03)


### Features

* **cli,mcp:** chained sandbox preview steps on simulated state ([db3cfbe](https://github.com/AreteA4/arete/commit/db3cfbef3fb477b73711d48662eb5b27007cb8e2))
* **cli,mcp:** chained sandbox preview steps on simulated state ([404b195](https://github.com/AreteA4/arete/commit/404b1958eae4fb8df804cc4f55341eb6484bac01))


### Bug Fixes

* **cli,mcp:** accept coverage_via in fields and refuse unknown field names ([2e27334](https://github.com/AreteA4/arete/commit/2e2733459d44dafe48cccaa3b2b53e6078292c4e))
* **cli,mcp:** exit 77 on sandbox grant refusals; accept coverage_via and refuse unknown fields ([b28eeb5](https://github.com/AreteA4/arete/commit/b28eeb5083e8dcf5b05313fe191d981528e33466))
* **cli,mcp:** harden chained preview against invokes, partial answers and stray fields ([86495d1](https://github.com/AreteA4/arete/commit/86495d1c44e5eaef3521fa1a8590fd213c882083))
* **cli,mcp:** keep scalar types through nulls and select raw program list keys ([e0d9e0c](https://github.com/AreteA4/arete/commit/e0d9e0c176eb859121c6bc41cae04abd1411c891))
* **cli,mcp:** make field validation agree with projection and the schema ([9790c0c](https://github.com/AreteA4/arete/commit/9790c0c85664458a9c1e947a25acfadc36fbaf2e))
* **cli,mcp:** make the chained dry run the default for dependent sequences ([ef7e055](https://github.com/AreteA4/arete/commit/ef7e0556a6b787c2978bcc7a9532c5fe579ddc25))
* **cli,mcp:** require full chain rows, keep step values out of errors ([33c108b](https://github.com/AreteA4/arete/commit/33c108beda29285646c6aa407bd33a47b37b541a))
* **cli:** abort a `read_view` connection when its read fails ([a9ea719](https://github.com/AreteA4/arete/commit/a9ea71913e9bab7ad0432c36d9884f59d38de13b))
* **cli:** answer an `a4 mcp` message over 16 MiB with an error for its id ([7b35205](https://github.com/AreteA4/arete/commit/7b352053b74203fd99f61aed82f647bbcc0c22a4))
* **cli:** answer oversized `a4 mcp` messages with an error and stop cancelled tool calls ([a9e2714](https://github.com/AreteA4/arete/commit/a9e2714d3f4d5133fc855b09afd22803a3c3d7e5))
* **cli:** bound the `describe_sdk` jobs cancelled calls leave behind ([05def90](https://github.com/AreteA4/arete/commit/05def9020715217378a42d90278c93c60eb0c249))
* **cli:** count aborted queued `describe_sdk` jobs within their bound ([81093c6](https://github.com/AreteA4/arete/commit/81093c6cf0e064a29e44688cb0a0b77e1050e56c))
* **cli:** exit 77 when a sandbox grant refuses the command ([f3d779b](https://github.com/AreteA4/arete/commit/f3d779b02974a1524ef80e363f121c7bbd9c5326))
* **cli:** keep a cancelled `a4 mcp` change droppable until it is sent ([37b8293](https://github.com/AreteA4/arete/commit/37b829341f3e091f4629c9d4593dc2ddd83987f5))
* **cli:** read an escaped `id` key in an `a4 mcp` message over 16 MiB ([84fed94](https://github.com/AreteA4/arete/commit/84fed9453ac8c8effd7d62a6570aafa998407bbd))
* **cli:** stop a cancelled `a4 mcp` tool call and close its connections ([3603cdf](https://github.com/AreteA4/arete/commit/3603cdf39e97b9ec4c9a842226a4f043c1ca0434))
* **cli:** stop a cancelled `read_view`'s stream connection at once ([e4afd1b](https://github.com/AreteA4/arete/commit/e4afd1bda317eebc6b2a666af38f565ead08afae))

## [0.63.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.62.1...arete-mcp-v0.63.0) (2026-12-02)


### Bug Fixes

* **cli,mcp:** show stack hosting status in a4 know protocol ([#601](https://github.com/AreteA4/arete/issues/601)) ([8c4b163](https://github.com/AreteA4/arete/commit/8c4b1632ecf51e781f24992d21acf8956dcd6b78))
* **mcp:** bound every network-backed MCP tool call with a deadline ([#604](https://github.com/AreteA4/arete/issues/604)) ([548f1ee](https://github.com/AreteA4/arete/commit/548f1ee01e7e652b2bd581ccd240b56286a5b4f3))
* **mcp:** cancelled calls to a slow tool can pile up running handlers without bound ([b4ea29a](https://github.com/AreteA4/arete/commit/b4ea29a16630085f8c612d11fbf98fb71a2edbb2))
* **mcp:** cap running request handlers so cancelled calls cannot pile up ([c5483f3](https://github.com/AreteA4/arete/commit/c5483f33e001d29828dbc2e09c1d01571c1e2373))
* **mcp:** keep stdio admissions through cancelled replies, handler panics and closing ([380168b](https://github.com/AreteA4/arete/commit/380168b31b1b33c50725d0d08ef143a0450e5602))
* **mcp:** keep stdio admissions through cancelled replies, handler panics and closing ([c1c7f67](https://github.com/AreteA4/arete/commit/c1c7f677d2ade900648bc928c289d0940ae7e502))
* **mcp:** let a4 mcp exit when stdin ends while nobody reads stdout ([415322a](https://github.com/AreteA4/arete/commit/415322ab98fd8c66b57041c3fbd5eb80ca0712de))
* **mcp:** never resubmit after an unknown submit, and guard protocol_execute re-runs ([#608](https://github.com/AreteA4/arete/issues/608)) ([d7ce22b](https://github.com/AreteA4/arete/commit/d7ce22b687e41b10476f188a2606b6f8ef59a888))
* **mcp:** refuse over-budget requests in the transport so refusals wait on stdout ([7faf5a0](https://github.com/AreteA4/arete/commit/7faf5a067610f3da432584d35f9253b5ad5e9f8c))
* **mcp:** stop reading stdin while replies wait on a stalled stdout ([#603](https://github.com/AreteA4/arete/issues/603)) ([b619b08](https://github.com/AreteA4/arete/commit/b619b08ccb1f3f6b79122e91fcd6328301bad4aa))
* **mcp:** support Content-Length framing on stdio alongside NDJSON ([#595](https://github.com/AreteA4/arete/issues/595)) ([1654f23](https://github.com/AreteA4/arete/commit/1654f23e4485b810d53d21d418574c8052ed1d82))
* **sandbox:** drop stale Jupiter /build swap guidance from sandbox_invoke and say validate in rules help ([#600](https://github.com/AreteA4/arete/issues/600)) ([991eb68](https://github.com/AreteA4/arete/commit/991eb68171b819202b1bc940d1823372827961c1))
* **sandbox:** make refusal hints correct on a first failure and say to deposit first when no obligation exists ([#602](https://github.com/AreteA4/arete/issues/602)) ([bad35dc](https://github.com/AreteA4/arete/commit/bad35dc0367baafd5a2a300932c462b7502a3b5c))

## [0.62.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.62.0...arete-mcp-v0.62.1) (2026-11-26)


### Bug Fixes

* stop sandbox_invoke telling agents to use /swap-instructions ([e19cc41](https://github.com/AreteA4/arete/commit/e19cc4134f670ce36cd463c6817ca00e1127427c))
* stop sandbox_invoke telling agents to use /swap-instructions ([b6d0043](https://github.com/AreteA4/arete/commit/b6d004330ed37fb6fb2da21cabb081f42cb3379b))

## [0.62.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.61.0...arete-mcp-v0.62.0) (2026-11-23)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.61.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.60.0...arete-mcp-v0.61.0) (2026-11-22)


### Features

* **cli,mcp:** find a program's accounts by the addresses they hold ([9b87643](https://github.com/AreteA4/arete/commit/9b876439e0155114494f0bf484eba859fc46cd82))
* **cli,mcp:** find a program's accounts by the addresses they hold ([421a90b](https://github.com/AreteA4/arete/commit/421a90b743540ef180169bffee8eb931d7d9661d))

## [0.60.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.59.0...arete-mcp-v0.60.0) (2026-11-21)


### Features

* **cli,mcp:** report the API build next to the client version ([e9cc1a6](https://github.com/AreteA4/arete/commit/e9cc1a62d25700a3fec3e4813d976c50d7e456f3))
* **cli,mcp:** report the API build next to the client version ([a1b4af6](https://github.com/AreteA4/arete/commit/a1b4af608414d33912ba6b8d9485e9d64d53a5d5))
* **explore:** show the named types an operation input references ([dc8e5b8](https://github.com/AreteA4/arete/commit/dc8e5b8048d16dfef9ee232680053bcebc154482))
* **explore:** show the named types an operation input references ([8a2dc0d](https://github.com/AreteA4/arete/commit/8a2dc0d44ff82e7d97b1e832cd5ee36b633a51ef))


### Bug Fixes

* **cli,mcp:** show the image digest and shorten build ids by characters ([1417c61](https://github.com/AreteA4/arete/commit/1417c61756924f4f7ba4a7183490f2e7153fc2c5))

## [0.59.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.58.0...arete-mcp-v0.59.0) (2026-11-21)


### Features

* **cli:** a4 sandbox preview, invoke and action ([c73f49c](https://github.com/AreteA4/arete/commit/c73f49cd02ad1c770c84bfffe231bdb8f821c9b5))
* **cli:** add a4 sandbox preview, invoke and action ([9e2ec55](https://github.com/AreteA4/arete/commit/9e2ec55ea14d7d400d1b8e6975d8a1c48894914f))

## [0.58.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.57.0...arete-mcp-v0.58.0) (2026-11-19)


### Features

* **cli,mcp:** show sandbox function input schemas ([954ce54](https://github.com/AreteA4/arete/commit/954ce54fbea0db8e4ac9514d6b85acd951c0b676))
* **cli,mcp:** show sandbox function input schemas ([dcdb273](https://github.com/AreteA4/arete/commit/dcdb273f09fd89bff99c366fec47b19f6f51fb46))
* **mcp:** run program functions from the sandbox tools with a `call` action ([43efe26](https://github.com/AreteA4/arete/commit/43efe26770a4ae327d5204f12040609928fb8539))
* **mcp:** run program functions from the sandbox tools with a `call` action ([5ceaef5](https://github.com/AreteA4/arete/commit/5ceaef514f21417c9913b66fe540672870439e9a))


### Bug Fixes

* **cli,mcp:** sandbox CLI and MCP papercuts ([79d1ab6](https://github.com/AreteA4/arete/commit/79d1ab65969b4fa920979d390ba5a1cfbce852d5))
* **mcp:** let the API refuse ungranted actions; describe the wallet change fields ([d499e06](https://github.com/AreteA4/arete/commit/d499e06526632e3cd625470046950de1b1902c84))
* **mcp:** say a SOL credit reads positive, as sandbox_history's solDelta ([b0898a1](https://github.com/AreteA4/arete/commit/b0898a186b0d0c80dd5a2c064e0773f1dff7b26c))

## [0.57.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.56.0...arete-mcp-v0.57.0) (2026-11-14)


### Features

* **cli,mcp:** discovery for every account; installs need known groups ([5a801c8](https://github.com/AreteA4/arete/commit/5a801c8316d33e5f2969529de9c06554e2d55a11))
* **cli:** refuse hidden commands; protocol projects need the install group ([bcb60e7](https://github.com/AreteA4/arete/commit/bcb60e76d24b2a86e66a510ad9de3660d531ed6c))
* **cli:** refuse hidden commands; protocol projects need the install group ([ffab68b](https://github.com/AreteA4/arete/commit/ffab68bff6a1419d046f642c90bdda1348bd2b14))


### Bug Fixes

* **cli,mcp:** limit the no-account install hook to CI and drop it from docs ([fc29bfb](https://github.com/AreteA4/arete/commit/fc29bfbbf72773f9ec19b87f5358f2b5d133be2c))

## [0.56.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.55.2...arete-mcp-v0.56.0) (2026-11-14)


### Features

* **cli,mcp:** gate project installs behind the install command group ([76b19cc](https://github.com/AreteA4/arete/commit/76b19cc6f97487a58d884a6afff0ac05f6d8ba73))
* **cli,mcp:** gate project installs behind the install command group ([8f2a36f](https://github.com/AreteA4/arete/commit/8f2a36fc3693275bf0f1b639847060fd87095506))
* **cli:** rename an agent and show its id ([968c08e](https://github.com/AreteA4/arete/commit/968c08e50d8542af4c0c5880aae39a80355075e4))
* **cli:** rename an agent and show its id ([7dc547b](https://github.com/AreteA4/arete/commit/7dc547bcf3f4ba93268c0ea63e5ad8b0d4f3bc84))

## [0.55.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.55.1...arete-mcp-v0.55.2) (2026-11-13)


### Bug Fixes

* **mcp,docs:** sandbox actions are invoke and withdraw; swaps are invoke ([c265f04](https://github.com/AreteA4/arete/commit/c265f04576661cf89c55c94c8e306e6d8eb273a4))
* **mcp,docs:** sandbox actions are invoke and withdraw; swaps are invoke ([ceffa4d](https://github.com/AreteA4/arete/commit/ceffa4d75a21592882ba2f85a22b8025de0532cf))

## [0.55.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.55.0...arete-mcp-v0.55.1) (2026-11-13)


### Bug Fixes

* **cli,mcp,docs:** the network fee is networkFeeLamports; feeLamports is the protocol's fees ([687f9f3](https://github.com/AreteA4/arete/commit/687f9f39d0efb59f70a647bbbb62c7e66a2f2443))
* **cli,mcp:** read the agent rules view's revision as a revision, not a format ([cbdca9f](https://github.com/AreteA4/arete/commit/cbdca9fd91ff20c87fd821b12741c59d577b5eb8))
* **cli,mcp:** read the agent rules view's revision as a revision, not a format ([80b020d](https://github.com/AreteA4/arete/commit/80b020de450586caacf5398beeaf692e02194025))
* **cli,mcp:** refuse sandbox Rules v2 with one line; v3 only ([ec47eb9](https://github.com/AreteA4/arete/commit/ec47eb9b1d8ee9c68e84700cb32da4a000d98e7e))
* **mcp,docs:** a replayed outage is retryable whatever the record's rejectCode ([40556f3](https://github.com/AreteA4/arete/commit/40556f3b80e7593ab3a85dd0cece1e31cbc80dec))
* **mcp,docs:** describe same-key replay, fee-inclusive outflow and guardPipeline on action records ([e29d033](https://github.com/AreteA4/arete/commit/e29d033c00691e6a5029b426516d060d9b55b13d))
* **mcp,docs:** describe same-key replay, fee-inclusive outflow and guardPipeline on action records ([0125476](https://github.com/AreteA4/arete/commit/01254766d24f763368bffbefb3005d45c4e35c7c))

## [0.55.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.54.1...arete-mcp-v0.55.0) (2026-11-12)


### Features

* **cli,mcp:** read programs and live views through a sandbox ([3ce731f](https://github.com/AreteA4/arete/commit/3ce731fb1a35580b185ffb035758d39fe1b1e7cc))
* **cli,mcp:** read programs and live views through a sandbox ([4a27d81](https://github.com/AreteA4/arete/commit/4a27d81911f40d636a30c7d9287298b53d969561))
* **mcp:** choose a sandbox from the agent's grants ([10eb761](https://github.com/AreteA4/arete/commit/10eb761493c73c11cdbe010df7969f3492ee2528))


### Bug Fixes

* **cli,mcp:** follow a sandbox choice made elsewhere, and the selected profile ([43c89cb](https://github.com/AreteA4/arete/commit/43c89cbf3d29c30fc33f2dcbd97a305de3cde168))
* **cli,mcp:** honour a connect key and keep --sandbox where it is needed ([005e933](https://github.com/AreteA4/arete/commit/005e933569cc46507742452c3ca82b5f4105cfda))
* **cli,mcp:** keep sandbox read refusals and choices intact ([3840bd8](https://github.com/AreteA4/arete/commit/3840bd866068bc2130e0af6134e0312249ac3898))
* **cli,mcp:** read through a sandbox when the API key is bound to one ([9e2dfe3](https://github.com/AreteA4/arete/commit/9e2dfe37f1bfab1a0e771b34c34059eaaacece35))
* **cli,mcp:** report a sandbox's refusal wherever a stream ends ([9b3b1bf](https://github.com/AreteA4/arete/commit/9b3b1bf67e846ec38fa4f24604021d044e3bb78f))
* **mcp:** keep a sandbox choice that could not be saved ([efdc951](https://github.com/AreteA4/arete/commit/efdc951d82902a6afcd0bc21f8b52003bc646c82))
* **mcp:** keep the sandbox choice when the choices file cannot be read ([e5e2fa8](https://github.com/AreteA4/arete/commit/e5e2fa81cc72b98413894c637b487e9eb60d1079))

## [0.54.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.54.0...arete-mcp-v0.54.1) (2026-11-10)


### Bug Fixes

* **deps:** clear new RustSec advisories for openssl, rmcp and libsqlite3-sys ([e99d38a](https://github.com/AreteA4/arete/commit/e99d38ac70856ae3cf6355d9392626b6a0119624))
* **deps:** clear new RustSec advisories for openssl, rmcp and libsqlite3-sys ([1b35ed7](https://github.com/AreteA4/arete/commit/1b35ed73280af1992a14bbe9923be61919cc3109))

## [0.54.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.53.1...arete-mcp-v0.54.0) (2026-11-10)


### Features

* **cli,mcp:** list and search a stack's views without knowing their ids ([862b7f8](https://github.com/AreteA4/arete/commit/862b7f8bd9905d5d6e3c530b95db914cd9b11a01))
* **cli,mcp:** list and search a stack's views without knowing their ids ([2645c3d](https://github.com/AreteA4/arete/commit/2645c3d093d24f6a2a3350c13272957ba5763971))
* **cli,mcp:** sandbox history and holdings, Rules v3 validation, Sandboxes (alpha) docs ([e65d939](https://github.com/AreteA4/arete/commit/e65d939b9a8f15912f8f50ac130b3195ca1ce84f))
* **cli:** show each action's Anchor events in sandbox history ([4a389af](https://github.com/AreteA4/arete/commit/4a389af9831a231eeea9bd3ebef69bd599a83bde))
* **cli:** show each action's Anchor events in sandbox history ([8607c3e](https://github.com/AreteA4/arete/commit/8607c3e16f14ba13964e2f971614de8b518c4b69))
* **mcp:** sandbox history and holdings reads, and Rules v3 validation ([7783910](https://github.com/AreteA4/arete/commit/7783910615d28ef0ca3d2339e7d0488a07af9443))


### Bug Fixes

* **cli,mcp:** keep filtered history within its limit and paging stable ([0a1e55b](https://github.com/AreteA4/arete/commit/0a1e55b9818beb1c6c0ae45405893a29ac624a04))
* **cli,mcp:** keep tool and composition file writes inside the project ([0de0314](https://github.com/AreteA4/arete/commit/0de0314e0f6c49097796b4d0e370bc4a225f6233))
* **cli,mcp:** keep tool and composition file writes inside the project ([f49040d](https://github.com/AreteA4/arete/commit/f49040d8cc67d3711325e9d069802b7da5938207))
* **cli,mcp:** say when discovery is signed out and make session refusals actionable ([08f860c](https://github.com/AreteA4/arete/commit/08f860cae0de5affda5b2940e82c1dc11dfbfa20))
* **cli,mcp:** say when discovery is signed out and make session refusals actionable ([76460a9](https://github.com/AreteA4/arete/commit/76460a97a055d6d064fcaf030ea340b7e24b3d15))
* **cli,mcp:** suggest stream and read commands that work for every listed view ([171341b](https://github.com/AreteA4/arete/commit/171341bc93beed718941a1c5082f11137054f3de))
* **cli:** distinguish ambiguous credential profiles from malformed credentials files ([ecf69ab](https://github.com/AreteA4/arete/commit/ecf69abb442ee2231b85c5390ac2be97726e9b86))
* **cli:** mark named events whose fields did not decode ([9c8950c](https://github.com/AreteA4/arete/commit/9c8950c7a96b87eab6ed10b83058d9871b023977))
* **cli:** report ambiguous credential profiles instead of "Failed to parse credentials file" ([e19d9ff](https://github.com/AreteA4/arete/commit/e19d9ff595f82788380cb8b19551297d808d27b1))
* **credentials:** suggest --profile and the project file only in CLI errors ([8bbc506](https://github.com/AreteA4/arete/commit/8bbc506c21d9f616998bca2794868f27d6ad7721))
* **mcp:** complete sandbox error envelope and local PDA derive ([674cbc8](https://github.com/AreteA4/arete/commit/674cbc8dc9ef989a6fd48f7e15012ccc4e7e54a8))
* **mcp:** complete sandbox error envelope and local PDA derive ([4a0c409](https://github.com/AreteA4/arete/commit/4a0c409aa15da7ca4672e4713fb12c1eb668ec33))
* **mcp:** count the signed-out note toward the tool-result limit ([a67862f](https://github.com/AreteA4/arete/commit/a67862f7f7bdf0fe4f4b8b6ecc1834fc277e1a32))
* **mcp:** create tool exports owner-only ([7cdd29d](https://github.com/AreteA4/arete/commit/7cdd29d1d0ca7f9cfe4426849091389c3a0528cd))
* **mcp:** hint a token shortfall as a token shortfall, not a SOL one ([2854774](https://github.com/AreteA4/arete/commit/28547743ddaf39ea4542f1200e7a60bf05b3e962))
* **mcp:** keep an unusable API answer retryable when refused locally ([98cfbf0](https://github.com/AreteA4/arete/commit/98cfbf0a2feeddc8472c0f67c1fc43fad2f69394))
* **mcp:** pick the token funds hint from the API's shortfall marker ([9ea037b](https://github.com/AreteA4/arete/commit/9ea037b8349eaef214b6659f8abbfe798bf65da2))
* **mcp:** recheck a confined capture's path just before writing it ([e2d5c30](https://github.com/AreteA4/arete/commit/e2d5c30e37cf57dfe94a8424c8e0a1d24743786b))
* **mcp:** write tool outputs through checked directory handles ([da5a25b](https://github.com/AreteA4/arete/commit/da5a25bee90951222b20038f5dcf12c0b62a08d9))

## [0.53.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.53.0...arete-mcp-v0.53.1) (2026-11-06)


### Bug Fixes

* **mcp:** harden the local signer policy across multi-transaction steps, CPI callees, dev targets and seeded allocations ([b3855b3](https://github.com/AreteA4/arete/commit/b3855b38773751747d9ea7b71a457a9365cc6997))
* **mcp:** local signer policy holds across multi-transaction steps, CPI callees, dev targets and seeded allocations ([3781d4e](https://github.com/AreteA4/arete/commit/3781d4e591e3d91f59a33fe252cf133877fde71d))

## [0.53.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.52.0...arete-mcp-v0.53.0) (2026-11-05)


### Features

* **cli,mcp:** hide commands and MCP tools the account is not entitled to ([0c47e36](https://github.com/AreteA4/arete/commit/0c47e36da9c79901646308239837b0d4d92a827a))
* **cli,mcp:** list only the command groups and MCP tools the account is entitled to ([c0b14c7](https://github.com/AreteA4/arete/commit/c0b14c76c383967eba397abc0fcb220b95fc59da))
* **cli,mcp:** read commandGroups with the API's group vocabulary ([f60742d](https://github.com/AreteA4/arete/commit/f60742d77e325db8074c4fd9085224b99cb386e0))
* **mcp:** one sandbox action tool, authed by a scoped sandbox token ([97a206f](https://github.com/AreteA4/arete/commit/97a206f848c217b6cdd4e96afb0e41aeb76ef7b6))
* **mcp:** one sandbox action tool, authed by a scoped sandbox token ([9ef4c51](https://github.com/AreteA4/arete/commit/9ef4c5130eb0e15f61aa12c81570daa30fc6049a))
* **mcp:** sandbox actions take a transaction format, v1 by default ([b8999f9](https://github.com/AreteA4/arete/commit/b8999f91803476ca070f70b8f009778c31df7679))
* **mcp:** sandbox actions take a transaction format, v1 by default ([48afc4b](https://github.com/AreteA4/arete/commit/48afc4bedccc84dd2e34db9aad81d64f8596e43a))


### Bug Fixes

* **mcp:** check the action against a renewed sandbox token before retrying ([34c135e](https://github.com/AreteA4/arete/commit/34c135ed8ff841fe7110c88271d4edd5b5b2aa1d))

## [0.52.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.51.2...arete-mcp-v0.52.0) (2026-11-04)


### Features

* **mcp:** sandbox wallet tools ([4ed1a6e](https://github.com/AreteA4/arete/commit/4ed1a6e9767444efd3e41926eb4cd2fdf17223fc))
* **mcp:** sandbox wallet tools ([7768adc](https://github.com/AreteA4/arete/commit/7768adc0ad133d43a9e5f02a8149ad6b10e624a3))


### Bug Fixes

* **mcp:** keep the idempotency key when a sandbox answer cannot be read, and bound sandbox output ([9a4492f](https://github.com/AreteA4/arete/commit/9a4492f701b3317c173ae92d60dd4fbc6cb74457))
* **mcp:** word the sandbox status description without a vendor name ([2f9b466](https://github.com/AreteA4/arete/commit/2f9b4665e678289c76b4b4493a17ac7717f25365))

## [0.51.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.51.1...arete-mcp-v0.51.2) (2026-11-01)


### Bug Fixes

* **cli,mcp:** accept camelCase keys in API responses ([e0c2610](https://github.com/AreteA4/arete/commit/e0c2610ffd4cf6535e65a58bd633e080653f99d2))
* **mcp:** keep stack connection info when the API sends camelCase ([f459c34](https://github.com/AreteA4/arete/commit/f459c3484b2c5927777cd1dcce535cff7673c239))
* **mcp:** report every stack auth field in one spelling ([6293644](https://github.com/AreteA4/arete/commit/6293644fe3551ffced5dab82df6d8f40cc3a432b))

## [0.51.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.51.0...arete-mcp-v0.51.1) (2026-11-01)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.51.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.50.0...arete-mcp-v0.51.0) (2026-10-31)


### Features

* **automations:** follow the dev environment switch; a4 dev keeps the client's production deployment ([10b8470](https://github.com/AreteA4/arete/commit/10b847026e824653db41c4a9f07d510ea067f485))
* **dev:** a4 dev promote --check lists what exists only in the environment ([973714d](https://github.com/AreteA4/arete/commit/973714d3a7c8570907752eeb7f2e60f97a8808ee))
* **dev:** a4 dev up serves the edge; a4 dev run ([47a2c54](https://github.com/AreteA4/arete/commit/47a2c5425ba763822a7385134651d83bad9f9d63))
* **dev:** one project per cloud dev environment ([a7fa8dd](https://github.com/AreteA4/arete/commit/a7fa8ddf2423da125589a55c1565c633319ee61a))
* **dev:** show the slot each environment stack started empty at ([5c3bdb7](https://github.com/AreteA4/arete/commit/5c3bdb7e4a0fc18f30f702690a82eed37543a9c0))
* **rust-sdk:** honour the dev environment switch; ARETE_ENVIRONMENT in a4 ([92d1b7a](https://github.com/AreteA4/arete/commit/92d1b7ae3caab6e42e9a2baa071456d56996d343))


### Bug Fixes

* **cli:** a takeover stops the session at once; checkouts at one path stay apart ([6a394fe](https://github.com/AreteA4/arete/commit/6a394fe62f081d74939aed6c76c006486ae30de7))
* **cli:** load locked stacks under the lease; stopping doesn't wait on the API ([1f7539f](https://github.com/AreteA4/arete/commit/1f7539fd0e63e4dbe73915cc04120337227a1df3))

## [0.50.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.49.0...arete-mcp-v0.50.0) (2026-10-29)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.49.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.48.1...arete-mcp-v0.49.0) (2026-10-29)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.48.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.48.0...arete-mcp-v0.48.1) (2026-10-28)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.48.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.47.0...arete-mcp-v0.48.0) (2026-10-27)


### Bug Fixes

* **mcp:** send an ambient API key only to a trusted Arete API ([46c39cf](https://github.com/AreteA4/arete/commit/46c39cf418fd53accc981346060446696cbbf726))
* **mcp:** send an ambient API key only to a trusted Arete API ([e71cb1c](https://github.com/AreteA4/arete/commit/e71cb1c6c67026a24283ab4bfc6ce840d557de29))

## [0.47.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.46.0...arete-mcp-v0.47.0) (2026-10-26)


### Features

* **cli,mcp:** a4 squads and account Squads MCP tools ([1e01027](https://github.com/AreteA4/arete/commit/1e010272d0612f2fcfe3377e984152c6c8af5226))
* **cli,mcp:** a4 squads reads and attaches account multisigs; dev add-proposer builds locally ([ed3e0d6](https://github.com/AreteA4/arete/commit/ed3e0d6ad7fe1968b9743ae9c864c9815d27ced8))
* **protocol:** check a release against the server before deploying ([443c48b](https://github.com/AreteA4/arete/commit/443c48b3161a4b3f32aa70aa711c3d60dce5bce6))
* **protocol:** check a release against the server before deploying ([7f2d37a](https://github.com/AreteA4/arete/commit/7f2d37a1f612dd8860296ba357ec68f1129e6add))


### Bug Fixes

* **dev:** redact a stream token once, and say where dev_status's usable URL is ([a9a584e](https://github.com/AreteA4/arete/commit/a9a584eba238847c7e780c5090f460485ac55f4f))
* **dev:** stop printing environment and stack tokens ([9388bc3](https://github.com/AreteA4/arete/commit/9388bc3d4448ee55422f47968673ccf2e6142bad))
* **dev:** stop printing environment and stack tokens ([84e9ac9](https://github.com/AreteA4/arete/commit/84e9ac92f0a6e41659d48d1e356558c5dc834b32))
* **protocol:** a remote check passes only on a check result and gives up in time ([53617e7](https://github.com/AreteA4/arete/commit/53617e75d4f59105e4a49fed594c39e64c8858ca))

## [0.46.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.45.0...arete-mcp-v0.46.0) (2026-10-24)


### ⚠ BREAKING CHANGES

* **protocol:** arete-protocol check and build refuse Squads steps whose multisig reads the instance, args, params or wallet. Declare the multisig as a resource and use resources.<name>.multisig.

### Features

* **protocol:** a Squads step's multisig comes from a resource ([b10b64f](https://github.com/AreteA4/arete/commit/b10b64f641edc7e193aae71d3a17eb4dec1bc9ad))

## [0.45.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.44.3...arete-mcp-v0.45.0) (2026-10-24)


### Features

* **cli,mcp:** bring-your-own Squads multisig onboarding ([ab5be0f](https://github.com/AreteA4/arete/commit/ab5be0f88a012da3d5d963447af5a86ae0a2482f))
* **cli,mcp:** bring-your-own Squads multisig onboarding ([41dd7a2](https://github.com/AreteA4/arete/commit/41dd7a21c005d13529e00b67885ab34b6ef17fcb))

## [0.44.3](https://github.com/AreteA4/arete/compare/arete-mcp-v0.44.2...arete-mcp-v0.44.3) (2026-10-23)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.44.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.44.1...arete-mcp-v0.44.2) (2026-10-23)


### Bug Fixes

* **automations:** harden signing after the threat-model review ([e7ee98c](https://github.com/AreteA4/arete/commit/e7ee98cf1206930d0cbb20dd9ecd2655c2a3c625))
* **signer:** refuse a step when the simulation reports no inner instructions ([345abe9](https://github.com/AreteA4/arete/commit/345abe9076a7c1a4f2319a2eef67b260c8101745))
* **signer:** refuse durable-nonce transactions ([8cb6ff3](https://github.com/AreteA4/arete/commit/8cb6ff3d0fc217328851c3a989743980a31900b1))

## [0.44.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.44.0...arete-mcp-v0.44.1) (2026-10-22)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.44.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.43.0...arete-mcp-v0.44.0) (2026-10-22)


### Features

* **automations:** signing policy in TypeScript with shared vectors ([83497fb](https://github.com/AreteA4/arete/commit/83497fb68a4b1ed442027d9a330d9b462258d67d))
* **automations:** signing policy in TypeScript with shared vectors ([37f3919](https://github.com/AreteA4/arete/commit/37f39193f50776e22e82971f7be1ab48b9e86eed))
* **automations:** target dev environments, then mainnet ([64292e6](https://github.com/AreteA4/arete/commit/64292e62804674b74c42e6fc07ebeab4f255804b))
* **automations:** target dev environments, then mainnet ([49aa2c5](https://github.com/AreteA4/arete/commit/49aa2c57870db74f86bcd9ac7982a9df62809152))

## [0.43.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.42.2...arete-mcp-v0.43.0) (2026-10-21)


### Bug Fixes

* **cli:** report dev step progress and expiry ([22517d5](https://github.com/AreteA4/arete/commit/22517d5b71db921f697dd2bf95dccc32b86d0dc6))
* **cli:** show progress while dev steps settle ([7b4e48f](https://github.com/AreteA4/arete/commit/7b4e48f38602288c89cb42fe22eb113ff2ddd1c8))

## [0.42.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.42.1...arete-mcp-v0.42.2) (2026-10-20)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.42.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.42.0...arete-mcp-v0.42.1) (2026-10-20)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.42.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.41.2...arete-mcp-v0.42.0) (2026-10-18)


### Features

* **mcp:** add protocol tools and cloud dev environments ([08fa666](https://github.com/AreteA4/arete/commit/08fa666d9dd78f5192573d571cd5b820f6f781ba))
* **mcp:** add protocol tools and cloud dev environments ([6e4f398](https://github.com/AreteA4/arete/commit/6e4f398309d9adaf5645d48b6d9445a44941905a))


### Bug Fixes

* **mcp:** preserve wallets and correct dev tool summaries ([88fb592](https://github.com/AreteA4/arete/commit/88fb592fca97fa2f1f6cf4f17bd0f04fc8c2170c))
* **mcp:** reject invalid wallet destinations without retrying ([9a7735a](https://github.com/AreteA4/arete/commit/9a7735ac118d0074c4413316f8306983a4bbe750))


### Dependencies

* The following workspace dependencies were updated
  * dependencies
    * arete-solana-contracts bumped from 0.2.0 to 0.3.0

## [0.41.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.41.1...arete-mcp-v0.41.2) (2026-10-13)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.41.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.41.0...arete-mcp-v0.41.1) (2026-10-13)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.41.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.40.0...arete-mcp-v0.41.0) (2026-10-12)


### Features

* **sdk:** show a runnable example and typed read results in SDK references ([983071b](https://github.com/AreteA4/arete/commit/983071b8a5199b99f849d99a798452f0304fe560))
* **sdk:** show a runnable example and typed read results in SDK references ([ff4694b](https://github.com/AreteA4/arete/commit/ff4694b84416d389915d13f449e6f2e3041f04b1))


### Bug Fixes

* **sdk:** type only untransformed results and unambiguous locals; mark example placeholders ([1dc8a97](https://github.com/AreteA4/arete/commit/1dc8a976f921e0eb118e943664d9b17e04d9f008))

## [0.40.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.39.0...arete-mcp-v0.40.0) (2026-10-12)


### Features

* **cli:** index SDK references and describe reads with the rows they read ([956f26d](https://github.com/AreteA4/arete/commit/956f26d3c25bc31cd5c388d1ffa32b33dba6f8ac))
* **cli:** index SDK references and describe reads with the rows they read ([fecff18](https://github.com/AreteA4/arete/commit/fecff1897269ee13ddb50f2d89ae893aec888753))
* **cli:** show which protocol rollup entries a narrowed search matched ([d309080](https://github.com/AreteA4/arete/commit/d30908083035b49b1fe14d663aef8789cf385880))
* **cli:** show which protocol rollup entries a narrowed search matched ([6b546aa](https://github.com/AreteA4/arete/commit/6b546aa6ad032c3c719f7af14762654413d19a83))

## [0.39.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.38.0...arete-mcp-v0.39.0) (2026-10-11)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.38.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.37.0...arete-mcp-v0.38.0) (2026-10-11)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.37.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.36.0...arete-mcp-v0.37.0) (2026-10-11)


### Features

* **cli,mcp:** surface the catalog's stack and program links ([e32547c](https://github.com/AreteA4/arete/commit/e32547cc81dc5d35d79959eb7f34ed8d70c9d6aa))
* **cli,mcp:** surface the catalog's stack and program links ([728d373](https://github.com/AreteA4/arete/commit/728d373ec598b0ad1388206fe041bcef7537f739))


### Bug Fixes

* **cli,mcp:** describe catalog links in tool help and warn on empty changed pages ([dc013ae](https://github.com/AreteA4/arete/commit/dc013aed1c16f97a71a7affc39e01641e4cae25a))
* **mcp:** show the SDK import from src/ in the reference ([8b72119](https://github.com/AreteA4/arete/commit/8b72119c1ad189686f4a9abf4a427b9d73c3bdf4))
* **mcp:** show the SDK import from src/ in the reference ([3a37c0f](https://github.com/AreteA4/arete/commit/3a37c0f937d97cbf45d1caf2d3c46dfd9bcdfcfe))

## [0.36.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.35.0...arete-mcp-v0.36.0) (2026-10-11)


### Features

* **cli,mcp:** per-SDK reference, a4 sdk describe, and a neutral install summary ([472dd43](https://github.com/AreteA4/arete/commit/472dd43e3d1bca22bb824ce8505961703e421fff))
* **mcp:** SDK reference model, renderer and describe_sdk tool ([3970a13](https://github.com/AreteA4/arete/commit/3970a1302eda491967ecf7ce504032ca85920d45))


### Bug Fixes

* **mcp:** accept full program paths in SDK reference read selections ([bbcd2f6](https://github.com/AreteA4/arete/commit/bbcd2f6044d33d62aa95738de56c6c211caa9a33))
* **mcp:** read large install descriptors and return only the summary ([4869b78](https://github.com/AreteA4/arete/commit/4869b78c742bfad42b5c1ffba84ab8d6972a5d56))
* **mcp:** say subscribe needs a connection from connect ([c9c8bdd](https://github.com/AreteA4/arete/commit/c9c8bdd00ea1b4590320572c69cebdd3f1dd2599))
* **mcp:** shape install descriptors larger than one tool result ([0e1fd2b](https://github.com/AreteA4/arete/commit/0e1fd2bf0c067cdb00355b1406f68bf5986187c2))

## [0.35.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.34.0...arete-mcp-v0.35.0) (2026-10-10)


### Features

* **cli,mcp:** live-stream indicator, related slugs and compact explore output ([790d608](https://github.com/AreteA4/arete/commit/790d608bb8a5f0ddf28358a63f90fc8c2b80f49b))
* **cli,mcp:** mark live stacks and make explore stack/program compact by default ([041952a](https://github.com/AreteA4/arete/commit/041952a8c4d787659271c5ccc2ca310ef576f605))


### Bug Fixes

* **mcp:** allow comments between readArgCounts entries ([e0d6a90](https://github.com/AreteA4/arete/commit/e0d6a909aaff5847b307205bfdd63fbd82374327))
* **mcp:** bound and harden stack extension read parsing ([93c77c4](https://github.com/AreteA4/arete/commit/93c77c4ec4a0daca960a3dc1ae47abd294cd9e5a))
* **mcp:** find readArgCounts by strict parse instead of lexing ([dbeb934](https://github.com/AreteA4/arete/commit/dbeb934c84e451d0e2642caa821c6159f3c2a891))

## [0.34.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.33.0...arete-mcp-v0.34.0) (2026-10-10)


### ⚠ BREAKING CHANGES

* **mcp:** search_knowledge omits `score` and `coverage_via` and returns 10 results by default. Pass `full: true` and `limit` for the previous content.
* **mcp:** the default responses of search_catalog, list_catalog_vocabulary, list_concepts, explore_stacks and explore_programs omit fields they used to include. Pass `full: true` for the previous content.

### Features

* **cli,mcp:** one-shot view reads and token-amount scale in schemas ([dbccc12](https://github.com/AreteA4/arete/commit/dbccc12d589c0b212291d97effdf196afe548a96))
* **cli,mcp:** one-shot view reads and token-amount scale in schemas ([fc45dfb](https://github.com/AreteA4/arete/commit/fc45dfbb04eb2b356b63f81c3ca9e22997317ac8))
* **mcp:** brief knowledge search and a catalog overview without filters ([fde07b2](https://github.com/AreteA4/arete/commit/fde07b207aa241ddf887e64541896e78d74b6b72))
* **mcp:** make discovery list and search tools brief by default ([84f2b5d](https://github.com/AreteA4/arete/commit/84f2b5d2cb137a4247a56606258080b85ef874a2))
* **sdk:** fall back to the a4 CLI login for server-side auth ([76d821d](https://github.com/AreteA4/arete/commit/76d821d150b1ea0c4d7349eb6a2f2c2552000bf6))
* **sdk:** fall back to the a4 CLI login for server-side auth ([6963931](https://github.com/AreteA4/arete/commit/696393133f7c7a377151c111e4f24610743d7140))


### Bug Fixes

* **cli,mcp:** keep --full output unchanged and bound reshaped results ([bf6ae0d](https://github.com/AreteA4/arete/commit/bf6ae0dd9240b06491a4955a62feda42568d7023))
* **mcp:** bound read_view results by the tool-result size cap ([f2be647](https://github.com/AreteA4/arete/commit/f2be647991c9e8a78bf36ec9f063783905101c66))
* **mcp:** bound read_view's stack lookup, read rows in view order, keep alias-ambiguous amounts out ([9700e6f](https://github.com/AreteA4/arete/commit/9700e6f8973896871be247b8d41510150066de5d))
* **mcp:** stop naming the credentials file in agent-facing output ([f6df8d6](https://github.com/AreteA4/arete/commit/f6df8d61a24a74df19e5ab600582ed221250c347))

## [0.33.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.32.0...arete-mcp-v0.33.0) (2026-10-09)


### Features

* **cli,mcp:** compact catalog output and friendlier MCP parameters ([1549bbd](https://github.com/AreteA4/arete/commit/1549bbd409c767ecb401970389aa13e718abfb0b))
* **cli,mcp:** compact catalog output and friendlier MCP parameters ([f21a344](https://github.com/AreteA4/arete/commit/f21a344ca1b40e54acd2944bebb4f22ef8d1e808))
* **sdk:** add server-only secretKey auth ([61e6766](https://github.com/AreteA4/arete/commit/61e6766c59bd4bfcb0e7df23c53e5906b070d4ed))
* **sdk:** add server-only secretKey auth ([b65b5ff](https://github.com/AreteA4/arete/commit/b65b5ff0b2d119b9afbb08920c448c063928e82d))

## [0.32.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.31.0...arete-mcp-v0.32.0) (2026-10-08)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.31.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.30.0...arete-mcp-v0.31.0) (2026-10-07)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.30.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.29.1...arete-mcp-v0.30.0) (2026-10-07)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.29.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.29.0...arete-mcp-v0.29.1) (2026-10-06)

### Dependencies

* Align all linked Arete packages at 0.29.1 after the hash dependency update.

## [0.29.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.28.0...arete-mcp-v0.29.0) (2026-10-05)


### Bug Fixes

* **auth:** stabilize agent trial bootstrap ([ed8046a](https://github.com/AreteA4/arete/commit/ed8046af9dd1ce404d7de3bd37cdcfe0b67dca00))
* **onboarding:** make agent trial bootstrap production-safe ([e9b42c0](https://github.com/AreteA4/arete/commit/e9b42c061e4565aa4166b1d9007eb2b1d29497db))

## [0.28.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.27.0...arete-mcp-v0.28.0) (2026-09-30)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.27.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.26.0...arete-mcp-v0.27.0) (2026-09-29)


### Features

* **discovery:** guide agent trials to starter stacks ([97883dc](https://github.com/AreteA4/arete/commit/97883dc21ee328a662befe24c8c3c06aa6a36a52))
* isolate agent credentials and propagate recovery actions ([cf3716a](https://github.com/AreteA4/arete/commit/cf3716a5bb888a265b05e292bca4ae706844f893))


### Bug Fixes

* address agent credential recovery review ([c5cdd56](https://github.com/AreteA4/arete/commit/c5cdd569037701bdfb4a252401c826c9a842f1f4))
* preserve MCP account status fields ([3134bed](https://github.com/AreteA4/arete/commit/3134beda351828c978423dfb7ba0bafc236f7a6d))

## [0.26.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.25.1...arete-mcp-v0.26.0) (2026-09-29)


### Features

* **explore:** attach curated field descriptions from catalog knowledge ([eaf6313](https://github.com/AreteA4/arete/commit/eaf63137cd5019f777900956df671e520c5ac567))
* **explore:** attach curated field descriptions from catalog knowledge ([9c38a3a](https://github.com/AreteA4/arete/commit/9c38a3a6a4c6af7bc64b2170d09149fa2c5d7dd9))


### Bug Fixes

* **explore:** skip the knowledge lookup where it cannot apply and bound it ([b2666d0](https://github.com/AreteA4/arete/commit/b2666d0f51dc039daef203d281dc67106acd373b))
* **mcp:** attach schema guidance only for the StackManifest it describes ([cd6e011](https://github.com/AreteA4/arete/commit/cd6e0115add59e92f58acd981673b0f888054e5d))

## [0.25.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.25.0...arete-mcp-v0.25.1) (2026-09-29)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.25.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.24.0...arete-mcp-v0.25.0) (2026-09-28)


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

## [0.24.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.23.1...arete-mcp-v0.24.0) (2026-09-27)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.23.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.23.0...arete-mcp-v0.23.1) (2026-09-25)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.23.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.22.4...arete-mcp-v0.23.0) (2026-09-25)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.22.4](https://github.com/AreteA4/arete/compare/arete-mcp-v0.22.3...arete-mcp-v0.22.4) (2026-09-24)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.22.3](https://github.com/AreteA4/arete/compare/arete-mcp-v0.22.2...arete-mcp-v0.22.3) (2026-09-24)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.22.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.22.1...arete-mcp-v0.22.2) (2026-09-24)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.22.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.22.0...arete-mcp-v0.22.1) (2026-09-23)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.22.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.21.0...arete-mcp-v0.22.0) (2026-09-22)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.21.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.20.4...arete-mcp-v0.21.0) (2026-09-21)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.20.4](https://github.com/AreteA4/arete/compare/arete-mcp-v0.20.3...arete-mcp-v0.20.4) (2026-09-20)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.20.3](https://github.com/AreteA4/arete/compare/arete-mcp-v0.20.2...arete-mcp-v0.20.3) (2026-09-19)


### Bug Fixes

* declare IDL types shared by several entities once per stack SDK ([d1151f7](https://github.com/AreteA4/arete/commit/d1151f7dea1783588a525ee432621b56f20740b8))

## [0.20.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.20.1...arete-mcp-v0.20.2) (2026-09-19)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.20.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.20.0...arete-mcp-v0.20.1) (2026-09-17)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.20.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.19.1...arete-mcp-v0.20.0) (2026-09-16)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.19.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.19.0...arete-mcp-v0.19.1) (2026-09-16)


### Bug Fixes

* **sdk,cli:** let a client recognise a configured hosted suffix ([6becadc](https://github.com/AreteA4/arete/commit/6becadcb9ff89157087b80eb6ec76c05c37aa281))
* **sdk,cli:** let a client recognise a configured hosted suffix ([dbf7139](https://github.com/AreteA4/arete/commit/dbf7139585b481db87d8890e352047e6ab11e6cf))

## [0.19.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.18.0...arete-mcp-v0.19.0) (2026-09-15)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.18.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.17.0...arete-mcp-v0.18.0) (2026-09-14)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.17.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.16.0...arete-mcp-v0.17.0) (2026-09-10)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.16.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.15.0...arete-mcp-v0.16.0) (2026-09-09)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.15.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.14.0...arete-mcp-v0.15.0) (2026-09-09)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.14.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.13.0...arete-mcp-v0.14.0) (2026-09-06)


### Features

* **cli,mcp:** add catalog discovery clients ([ef7616f](https://github.com/AreteA4/arete/commit/ef7616ff15e944425a4964448a5f69e9a9e19b39))
* register catalog bundle identities and add catalog discovery clients (Plan 039) ([146b9b9](https://github.com/AreteA4/arete/commit/146b9b9ab9516f7d3e2555b79c11a489fd6b3be8))


### Bug Fixes

* **cli,mcp:** paginate catalog search, pin install refs, harden slugs ([c862623](https://github.com/AreteA4/arete/commit/c8626233d27c22736a3209634ab10aecd228217c))

## [0.13.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.12.0...arete-mcp-v0.13.0) (2026-09-03)


### Features

* agent-first onboarding (self install/update, init, doctor, mcp, signed installers) ([fb58c5b](https://github.com/AreteA4/arete/commit/fb58c5b023ffa7d52b1188d8a21c392440ed7aa8))
* **cli:** agent-first onboarding: self install/update, init, doctor, mcp, auth signup ([838a878](https://github.com/AreteA4/arete/commit/838a878e8bbe25fb841ae59bae06b99b763b52a3))

## [0.12.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.11.0...arete-mcp-v0.12.0) (2026-09-02)


### Features

* **cli:** add Arete project manifest dependencies ([729dd97](https://github.com/AreteA4/arete/commit/729dd97284335f4879a65eace78f98e69cc9fd18))

## [0.11.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.10.0...arete-mcp-v0.11.0) (2026-09-01)


### Features

* expose knowledge layer tools in the MCP server ([7886a9f](https://github.com/AreteA4/arete/commit/7886a9f28faea14182fd09cb15828c845f749a41))
* expose the curated knowledge layer via CLI, MCP, and operation brands ([3a6bc01](https://github.com/AreteA4/arete/commit/3a6bc01a6ce78f66609573656db3344a123b3e44))


### Bug Fixes

* fall back to the default API URL when ARETE_API_URL normalizes to empty ([540f328](https://github.com/AreteA4/arete/commit/540f32849f73c0b545c062bfffcdd24cf2d1f0d7))
* make normalized credential key lookup deterministic ([41c9f81](https://github.com/AreteA4/arete/commit/41c9f8129e5737313bff67097ad77c1a5bcdcfb4))
* **mcp:** match credential lookup hosts case-insensitively ([efcf666](https://github.com/AreteA4/arete/commit/efcf6664280418efff2b071d568a5fdf901833b8))
* **mcp:** strip FQDN trailing dot in credential URL lookup ([3a3ed81](https://github.com/AreteA4/arete/commit/3a3ed81d0924006effdd245ccbe325b5ea0d07a2))
* normalize API URLs when matching credential keys ([f6c90ee](https://github.com/AreteA4/arete/commit/f6c90ee46ee74af8f858efd2d4ee8b9c2d3bed43))

## [0.10.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.9.1...arete-mcp-v0.10.0) (2026-08-22)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.9.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.9.0...arete-mcp-v0.9.1) (2026-08-20)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.9.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.8.2...arete-mcp-v0.9.0) (2026-08-18)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.8.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.8.1...arete-mcp-v0.8.2) (2026-08-17)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.8.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.8.0...arete-mcp-v0.8.1) (2026-08-16)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.8.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.7.2...arete-mcp-v0.8.0) (2026-08-16)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.7.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.7.1...arete-mcp-v0.7.2) (2026-08-15)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.7.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.7.0...arete-mcp-v0.7.1) (2026-08-15)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.7.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.6.0...arete-mcp-v0.7.0) (2026-08-14)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.6.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.5.0...arete-mcp-v0.6.0) (2026-08-13)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.5.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.4.1...arete-mcp-v0.5.0) (2026-08-12)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.4.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.4.0...arete-mcp-v0.4.1) (2026-08-02)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.4.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.3.0...arete-mcp-v0.4.0) (2026-07-31)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.3.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.2.0...arete-mcp-v0.3.0) (2026-07-22)


### Features

* add WebSocket v2 and reactive ORE stack workflows ([ce37702](https://github.com/AreteA4/arete/commit/ce3770249a0899dd0be37f47cac2deeaa4e58511))


### Bug Fixes

* scope MCP cached reads to exact subscriptions ([4b1e51a](https://github.com/AreteA4/arete/commit/4b1e51a80ea72714f619d00fc1325c5ad9fa6d33))

## [0.2.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.5...arete-mcp-v0.2.0) (2026-07-13)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.5](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.4...arete-mcp-v0.1.5) (2026-06-18)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.4](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.3...arete-mcp-v0.1.4) (2026-06-17)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.3](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.2...arete-mcp-v0.1.3) (2026-05-30)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.2](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.1...arete-mcp-v0.1.2) (2026-05-22)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.1](https://github.com/AreteA4/arete/compare/arete-mcp-v0.1.0...arete-mcp-v0.1.1) (2026-04-30)


### Miscellaneous Chores

* **arete-mcp:** Synchronize arete versions

## [0.1.0](https://github.com/AreteA4/arete/compare/arete-mcp-v0.0.1...arete-mcp-v0.1.0) (2026-04-21)


### Features

* add npm wrapper for a4-mcp ([43107e8](https://github.com/AreteA4/arete/commit/43107e8a85ce93e0f18316a2cbd14c6cd94bb991))


### Dependencies

* The following workspace dependencies were updated
  * dependencies
    * arete-sdk bumped from 0.0.1 to 0.1.0
