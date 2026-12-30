# Changelog

## [2.3.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v2.2.0...v2.3.0) (2026-12-30)


### Features

* add UCP Tool Schema Profile (ucp-tool-core/v1), Platform conformance kit, and W008-W012 source lints ([#117](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/117)) ([42605a5](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/42605a5e041fbc9009d2df83786e8135ccdcf958))
* **compiler:** add static linker, contained acquisition, exact compaction, export, and [#104](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/104) fix ([#135](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/135)) ([0593369](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/059336957b46978089a6d667abfd0da55d395057))


### Bug Fixes

* **linter:** resolve $anchor and percent-encoded ref fragments ([#141](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/141)) ([033b46a](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/033b46a7c25297441feebc2335dc96edc353ec8d))
* **linter:** validate examples behind cross-file refs ([#140](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/140)) ([3875cd3](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/3875cd35a710524a4674e8d805c06ec38675fd03))
* **resolver:** prune conditionals that require an omitted property ([#129](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/129)) ([ec8817c](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/ec8817c134819890e580e3b98ebd8e69b5758eb8))

## [2.2.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v2.1.1...v2.2.0) (2026-12-14)


### Features

* **deps:** clear CVEs, disable jsonschema default retrievers, unify on reqwest 0.13 + rustls, bump MSRV to 1.91 ([#130](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/130)) ([6040637](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/6040637582e1e6799b94fa01e3410203168d6751))


### Bug Fixes

* **codegen:** bound vendor prefixes to the schema dir and keep colliding variants apart ([#132](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/132)) ([97d46c4](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/97d46c418481b273e3bf76438088f95802f42a85))
* **linter:** accept cancel in VALID_OPERATIONS ([#126](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/126)) ([b3a3e6e](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/b3a3e6e5c380da98ec19dee6f5cba388d124c50e))

## [2.1.1](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v2.1.0...v2.1.1) (2026-12-04)


### Bug Fixes

* **codegen:** compose sibling extension wrapper refs instead of overwriting ([#112](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/112)) ([daadc8e](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/daadc8e131b4752c6b0c284ff50fd536b03c5fe4))
* **codegen:** qualify generic file, manifest, and record $defs names ([#115](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/115)) ([6c6269a](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/6c6269aaa3dcb06e3cf5bd510522a77c49f903fc))
* **loader:** resolve pointer fragments through arrays and empty keys ([#105](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/105)) ([8b207fe](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/8b207fe62b2bb863a7e43ca079d73dea1c57a651))

## [2.1.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v2.0.0...v2.1.0) (2026-12-01)


### Features

* **openapi:** add directory-scoped full-vertical OpenAPI 3.1 catalog mode ([#107](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/107)) ([041bb6f](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/041bb6f7c6b071a121f5edd2b2eeb89f5c66011b))
* **openapi:** preserve, merge, and prune OpenAPI security schemes ([#109](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/109)) ([673ed6f](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/673ed6fda03f3a0b50d37ce3ca34c31294600201)), closes [#108](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/108)
* **validator:** enable Draft 2020-12 format assertions and stdin payload input ([#106](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/106)) ([de361ac](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/de361ac40bdc597456d68f15902d3ff12d877fd2))


### Bug Fixes

* **codegen:** propagate directional slicing across transitive schema refs ([#110](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/110)) ([eaa9ae9](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/eaa9ae9a6aa498a4da3103cb23606a7ce5e6b596))
* lint refs and annotations in schemas named with instance keywords ([#91](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/91)) ([0e7145f](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/0e7145ff599f10a2065c3510e5ca42ce1a99d80a))
* **loader:** don't anchor refs inside embedded resources ([#103](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/103)) ([19d2905](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/19d29059660093f5c247b32cb4aeb55bc4db0660))
* **openapi:** fall back to seeded defaults when template info.version or info.title is not a string ([#99](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/99)) ([65ebc57](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/65ebc5763cef5f849ef99beb6a6ee458731574f7))


### Performance Improvements

* **loader:** fetch each remote schema once per composition ([#94](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/94)) ([f030576](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/f0305762b37e82c3b73955befc84fbf6d0c3ee0e))

## [2.0.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v1.4.1...v2.0.0) (2026-11-13)


### ⚠ BREAKING CHANGES

* ComposeError::UnknownParent is removed. Match arms naming it must be deleted; the equivalent condition now surfaces as ComposeError::OrphanExtension.

### Features

* **codegen:** add AST shape normalizers and inline conditional variant hoisting ([#86](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/86)) ([ab949f2](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/ab949f230824c82e27f71b328c19b33061760ccf))
* **codegen:** add capability reachability, composition, and generate_types() API ([#83](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/83)) ([2155380](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/2155380a5871df35e71b6032e69f134eaa788992))
* **codegen:** add directional schema slicing and $ref alignment ([#82](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/82)) ([b8433ff](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/b8433ff990d8122892102a9734352e85c886b9f0))
* **codegen:** add identifier naming, UCP keyword stripping, and $defs ref rewriting ([#81](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/81)) ([26a92a5](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/26a92a5494c39df92885318f9c87f7b60f435d42))
* **codegen:** add self-contained .well-known/ucp profile scoping for generate-types ([#85](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/85)) ([56a3138](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/56a3138d4ec399bfd2aefb6c3bb854d31a571022))
* **codegen:** discover and register decentralized extended subtypes into open unions ([#88](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/88)) ([99acbc6](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/99acbc6922a9bb2de00801944876428a0247caa9))
* **codegen:** lower open string discriminator unions into ordered anyOf with &lt;Union&gt;Base ([#87](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/87)) ([27e360c](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/27e360c204744702d0a38f290278535f4502a0c7))
* **codegen:** normalize DTO openness and strip non-string-mapped format patterns ([#97](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/97)) ([089ecab](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/089ecab4bbaa1f726382108629da496eb8422b99))
* **compose:** accept parent-keyed defs for extensions of extensions ([#100](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/100)) ([09550a6](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/09550a6b13e9fd83f3733189f2dc31a0878defbd))
* **openapi:** add profile-driven OpenAPI 3.1 service and type binding (generate-openapi) ([#89](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/89)) ([2ce04cc](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/2ce04ccdcd529416808160b8419e97a91483a1f7))


### Bug Fixes

* close explicitly open composition branches in strict mode ([#77](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/77)) ([f8f5f38](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/f8f5f3808ee75d9d90f4cde4572a6b745aba448b))
* compose extensions when any parent is active ([#39](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/39)) ([613ee80](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/613ee804c4bad1efa0d98cd60b582a9c8a4599e6))
* detect nullable allOf type conflicts ([#58](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/58)) ([c37f695](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/c37f695d0acac5f84ca83f2f13dd38aa201c24d4))
* escape lint diagnostic pointers ([#65](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/65)) ([5fef349](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/5fef349f5c46a72d1c371a94b72bdffda05c052e))
* **linter:** skip the $id check for OpenAPI and OpenRPC service definitions ([#49](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/49)) ([ccaa20b](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/ccaa20bee61044ce1d177ebc14beb5c36e69db46))
* preserve instance annotation fields ([#62](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/62)) ([5e87062](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/5e87062a886bd8b47a161c79480fb82cad57c352))
* preserve schema resource identity in bundling, composition, and selection ([#66](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/66)) ([9f91c3d](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/9f91c3d497d8f9d7f4051fbfb49b2262536acfd7))
* reject unsupported lint output formats ([#54](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/54)) ([16de190](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/16de190a80f48340e49e0af852c3916092d44247))
* skip example checks in instance data ([#64](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/64)) ([dd4f7c7](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/dd4f7c7af80d0a70d5170b8a20279112ffddcb10))
* skip ref checks in instance data ([#63](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/63)) ([a0fc4fc](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/a0fc4fc189add7da533c981bdb3d8a36950e0602))
* stop crawl external refs and the local base retriever from doubling a path segment ([#72](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/72)) ([6a11b45](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/6a11b450ce2f639ac3c8833e7b05c8646fc5b5f7))
* stop rewriting a required that is not an array of strings ([#78](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/78)) ([c3f4181](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/c3f41819c7e240cd0561b654d9dc24d5549ef042))
* validate capability version dates ([#50](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/50)) ([04d2217](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/04d2217e3c22ffc39e7427d5f601ca2201cc441f))
* validate examples through internal refs ([#59](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/59)) ([a4e53bd](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/a4e53bd46b1c60f5d191f2e49021fbc38138759c))

## [1.4.1](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v1.4.0...v1.4.1) (2026-07-24)


### Bug Fixes

* accept exact authority match in binding ([#41](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/41)) ([9b5c320](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/9b5c32066f0fe5f50918ec612ba43ad70e2547e3))

## [1.4.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v1.3.0...v1.4.0) (2026-06-25)


### Features

* enforce namespace authority binding ([#34](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/34)) ([6c3fb58](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/6c3fb583ce801e28b4f4ffd85fea7de8798b281c))

## [1.3.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v1.2.0...v1.3.0) (2026-06-16)


### Features

* container validation for multi-message schemas ([#31](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/31)) ([ea8650d](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/ea8650d9229f2c43eaf4b813f6ae3cef1adbf8bd))
* support URL mapping in `resolve --bundle` + `validate --schema` ([#27](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/27)) ([be4400e](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/be4400e94796555a2a43f6b3adf346f4b21f8ed1))

## [1.2.0](https://github.com/Universal-Commerce-Protocol/ucp-schema/compare/v1.1.0...v1.2.0) (2026-03-10)


### Features

* add --include-future flag to resolve ([#19](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/19)) ([86bd728](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/86bd72876a1e5b05beba554d83d8a2ec8dce48bf))
* add conventional commits workflow ([#11](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/11)) ([ab1a15e](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/ab1a15eb177bd633a83a55e705a2735534e091c3))
* add GitHub Action to publish to crates.io on tag push ([#13](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/13)) ([cc0ac77](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/cc0ac779d05a3e78a858d484a450661307251f93))
* type conflict detection & extension visibility control ([#16](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/16)) ([26b46b4](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/26b46b4a3d4333d270100dc27abe20fc5f929d86))
* validate `requires` constraints on extension schemas ([#20](https://github.com/Universal-Commerce-Protocol/ucp-schema/issues/20)) ([66e3bb7](https://github.com/Universal-Commerce-Protocol/ucp-schema/commit/66e3bb77d56f6c8a8ddeefa6ed368dbfa1a59e92))
