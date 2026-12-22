# Changelog

## 0.15.1 (2026-12-22)

### Fixes and performance

- **recording:** save audio in the background without blocking the next recording ([5eeff16](https://github.com/bubaley/hearfolio/commit/5eeff1662f038d91864603cc8599d44cc4f61cd7))

### Maintenance

- **release:** resolve Maven Central through Google's mirror for Android ([1521649](https://github.com/bubaley/hearfolio/commit/152164963a8bb054b76a8ebe62df8f0e25fa05bb))

## 0.15.0 (2026-12-09)

### Features

- **android:** accept shared audio and make the upload flow honest ([aab9204](https://github.com/bubaley/hearfolio/commit/aab92044b83ae8d0b8448e956bd2e85f53cee9e0))

## 0.14.3 (2026-11-24)

### Fixes and performance

- **org:** show cloud recordings with timings, speakers and Markdown ([6137eed](https://github.com/bubaley/hearfolio/commit/6137eede7f4ed0f57bb075d149e9e9f71ddc6af2))

## 0.14.2 (2026-11-24)

### Fixes and performance

- **postprocess:** let a result use the model's full output limit ([4f0dbef](https://github.com/bubaley/hearfolio/commit/4f0dbefd8f66f20fe7fe1f9185683294f9592578))

### Maintenance

- **release:** bound apt installs on the Linux runner and retry slow mirrors ([28c6fd0](https://github.com/bubaley/hearfolio/commit/28c6fd0b0b6fca46dc01bcca84c7cbba5d94c92c))

## 0.14.1 (2026-11-23)

### Fixes and performance

- **recording:** survive long recordings and keep the UI free while transcribing ([35307cc](https://github.com/bubaley/hearfolio/commit/35307cc94d9a0d1bdb3e3510312daf6b9984ebb9))

## 0.14.0 (2026-11-16)

### Features

- **transcription:** one speaker's continuous speech reads as one paragraph ([5b1b764](https://github.com/bubaley/hearfolio/commit/5b1b764c5d6db763cb33687feb2377add831e3d0))

## 0.13.0 (2026-11-15)

### Features

- **transcription:** keep phrase timings and speakers from speech-to-text models ([c8dcd1c](https://github.com/bubaley/hearfolio/commit/c8dcd1c15ff6d5d6048a1255bd2326d3abac66c0))

## 0.12.0 (2026-11-14)

### Features

- unify the app UI and remove device-to-device transfer ([cfb86df](https://github.com/bubaley/hearfolio/commit/cfb86df09c4972cb082bd4abd0ad208cafa2cedb))

## 0.11.2 (2026-11-13)

### Fixes and performance

- **org:** tell a storage refusal from a lost network ([234222b](https://github.com/bubaley/hearfolio/commit/234222b93cb8205700f78d00ea3aed560f09c142))

## 0.11.1 (2026-11-13)

### Fixes and performance

- **android:** never ignore a record tap after a cold start; freeze the clock at pause ([c64609e](https://github.com/bubaley/hearfolio/commit/c64609e454a751327379bfca254489295be0a37b))
- **org:** resume uploads after the network returns; return to a running recording ([8bb75e0](https://github.com/bubaley/hearfolio/commit/8bb75e0f07fb76d777bd22c6d6ded1db06eff905))
- keep a reaped job from touching its retry's progress, files and archive ([c7010af](https://github.com/bubaley/hearfolio/commit/c7010af9b8e0c655d1ff682609e4904a3a275eb5))
- never leave the app permanently busy; explain and stop running work ([57d304f](https://github.com/bubaley/hearfolio/commit/57d304fde5c362c2db1ce54747a9c75cee489d24))

### Maintenance

- embed the Common Controls manifest in Windows test binaries ([5d800d0](https://github.com/bubaley/hearfolio/commit/5d800d0a1f63ef08dcac1dc5c7587e2c7f192a30))

## 0.11.0 (2026-11-13)

### Features

- **cloud:** connect Hearfolio Cloud organizations, upload and sync recordings ([ff557eb](https://github.com/bubaley/hearfolio/commit/ff557eb315af9ceff0dc072ef3f2950a1f3bd61d))

### Fixes and performance

- **cloud:** isolate accounts on re-login, keep upload progress on rejections, split the library mirror ([ce0587b](https://github.com/bubaley/hearfolio/commit/ce0587bf54f6d912d062a8dc741a3cfb1b66f308))
- **cloud:** report unanswered segments, keep paid progress across updates, respect model output limits ([2b03881](https://github.com/bubaley/hearfolio/commit/2b03881a0418b9e2ebbc0347ff2a3adef7a7a81c))
- smooth recorder, confirmations, resilient OpenRouter segments and crash recovery ([ddebaea](https://github.com/bubaley/hearfolio/commit/ddebaeafcdb8fcf40cd8f2ed19bc34d9471a6d32))

### Maintenance

- **cloud:** send Origin on consent and replay the used code last in the live e2e ([8c2978d](https://github.com/bubaley/hearfolio/commit/8c2978d9086bf204c051bf645fc87018aac635e3))
- **cloud:** live end-to-end check and organization docs ([0255ecb](https://github.com/bubaley/hearfolio/commit/0255ecbba091ef3efbb7d8b60727290ea126608d))

## 0.10.0 (2026-10-28)

### Features

- archive screen to recover, retry and export unprocessed recordings ([04f3f29](https://github.com/bubaley/hearfolio/commit/04f3f29d93a383b635bc668e62ce23fdd611e4f7))

## 0.9.0 (2026-10-22)

### Features

- smooth recorder, paced text and progress, configurable segment length ([a116bae](https://github.com/bubaley/hearfolio/commit/a116bae5507bd0249c790bd419bbba981f711a48))

## 0.8.0 (2026-10-22)

### Features

- simplify recording flow, keep Android transcription alive, shrink recordings ([ce6539a](https://github.com/bubaley/hearfolio/commit/ce6539ae1731e7f856726bf4d49376ca83129a39))

### Maintenance

- fetch Ubuntu packages from the main archive with mirror fallback ([bcfd011](https://github.com/bubaley/hearfolio/commit/bcfd0110789c388ea442cf357efe927098077c1a))
- speed up checks and fix the Android recorder smoke test ([76fbfef](https://github.com/bubaley/hearfolio/commit/76fbfef5d4201a4394fa5be3d50c814d48cb03ba))

## 0.7.0 (2026-10-15)

### Features

- **transfer:** add resumable LAN transfers and automatic peer discovery (#2) ([56a6164](https://github.com/bubaley/hearfolio/commit/56a616420614bfd44e21101e4886a7e3d464013c))

## 0.6.3 (2026-10-12)

### Fixes and performance

- **android:** keep recorder startup identity and foreground lifecycle consistent ([95f2bf5](https://github.com/bubaley/hearfolio/commit/95f2bf5c07f407c19aafc156988412208dd0c4e2))

### Maintenance

- **android:** cover screen lock and background recorder recovery ([1434199](https://github.com/bubaley/hearfolio/commit/1434199763c2ef292b189822225d279e7d85f9e7))
- **android:** verify recorder lifecycle in an installed APK ([b3698ea](https://github.com/bubaley/hearfolio/commit/b3698ea01bfe5aebb3ff0af99eddb40265fe0024))

## 0.6.2 (2026-10-12)

### Fixes and performance

- **android:** release recovered recorder lock before cleanup ([565ca9c](https://github.com/bubaley/hearfolio/commit/565ca9c6dafc36ee9df3bd1ec755cff49184ae48))
- **android:** restore recorder ownership across app lifecycle ([bfaf2c0](https://github.com/bubaley/hearfolio/commit/bfaf2c065a22740b12875c8ea41298fce59481b5))

## 0.6.1 (2026-10-12)

### Fixes and performance

- **android:** preserve recorder sessions and simplify sharing ([2379058](https://github.com/bubaley/hearfolio/commit/2379058313d6045ccc8170a2e1931a205539db7f))

## 0.6.0 (2026-10-12)

### Features

- **android:** recover background work and refine native workflows ([22bc7aa](https://github.com/bubaley/hearfolio/commit/22bc7aa71458be67bb25771ef409008917bb53ea))

### Fixes and performance

- **android:** compile recording recovery services ([9f9a855](https://github.com/bubaley/hearfolio/commit/9f9a855d6ec1ff59a6b2a3452a8db0ef0c59a280))

## 0.5.0 (2026-10-09)

### Features

- **android:** add background transfers and lock-screen recording ([cadf1ff](https://github.com/bubaley/hearfolio/commit/cadf1ff7c7e379a2164eeab001a9e0b31d98bbe4))
- **transfer:** share recordings through paired devices ([d233fea](https://github.com/bubaley/hearfolio/commit/d233feaca5d3ecf2cf45d402579f78129229ec6e))

### Fixes and performance

- **transfer:** update the original recording on return ([a251070](https://github.com/bubaley/hearfolio/commit/a2510707da29c4a4c01bbe96e9e9c32449b3a569))

### Maintenance

- merge main into device transfer branch ([2396fe4](https://github.com/bubaley/hearfolio/commit/2396fe41c3d70a4eab1e6d188625c20540e18d7e))

## 0.4.2 (2026-10-09)

### Fixes and performance

- **android:** use processed microphone capture with automatic gain ([a5639ba](https://github.com/bubaley/hearfolio/commit/a5639baca8526b6d671df71b6f92a0c2afb577ae))

## 0.4.1 (2026-10-09)

### Fixes and performance

- **macos:** include microphone access in hardened signatures ([3e32af5](https://github.com/bubaley/hearfolio/commit/3e32af59e03cdb4ead8026fa8d69b506d51f8f8d))

## 0.4.0 (2026-10-09)

### Features

- **app:** add native recording and reusable text processing ([ad751e1](https://github.com/bubaley/hearfolio/commit/ad751e16a393ee0565541568f65b5fdda473f53c))

### Fixes and performance

- **android:** isolate the audio sharing file provider ([388b8d0](https://github.com/bubaley/hearfolio/commit/388b8d09af7e7c16fd65c92091a413c98bb979d6))

## 0.3.1 (2026-10-07)

### Fixes and performance

- **app:** restore macOS restart and desktop recording ([b814826](https://github.com/bubaley/hearfolio/commit/b81482691dff158e866b4ccf67d4ac3586118f7f))

### Maintenance

- **android:** make cached SDK components writable ([49185d2](https://github.com/bubaley/hearfolio/commit/49185d21687d897fb0dfd7ae4d4d8cabb935d02b))

## 0.3.0 (2026-10-07)

### Features

- **app:** add microphone recording and Windows releases ([51242dc](https://github.com/bubaley/hearfolio/commit/51242dca8b01c1f7536eb929a8ccd27f270e0660))

## 0.2.1 (2026-10-07)

### Fixes and performance

- **storage:** preserve completion order when moving recordings ([8a4fc9c](https://github.com/bubaley/hearfolio/commit/8a4fc9c6c274878a0fa338deee9ea0caeca1c918))
- **release:** package signed Android and Linux media artifacts ([455085c](https://github.com/bubaley/hearfolio/commit/455085cbc673738341ac614838fadae3b075816e))
- **app:** restore compatible recording modes and Linux media support ([665d2b0](https://github.com/bubaley/hearfolio/commit/665d2b0c37d73440f0b702b9d721cb8e81469f63))

## 0.2.0 (2026-10-07)

### Features

- **app:** add localized recordings and cross-platform releases ([9dcd67d](https://github.com/bubaley/hearfolio/commit/9dcd67d61e838498bfef44514cf41b6ee4ffb221))
- **app:** add Hearfolio transcription desktop app ([feacb41](https://github.com/bubaley/hearfolio/commit/feacb41fdebe0201d25005a3a8dd3563fabeb403))

Release entries are generated from Conventional Commits by the release workflow.
The source baseline is 0.1.0; the first release includes all commits in the repository.
