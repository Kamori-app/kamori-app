# Этап 1. Зелёный main: план реализации

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** CI и аудит зависимостей проходят на одном коммите, локальная база не падает при параллельном первом открытии, а документация честно описывает текущие ограничения.

**Architecture:** Одна ветка сводит обновления из одиннадцати PR dependabot и нужные правки кода. SQLCipher инициализируется один раз через единственную функцию открытия базы, обход которой запрещает clippy. Неработающий слой кэша CI удаляется.

**Tech Stack:** Rust 1.100.0, Bun 1.4.5, TypeScript 6, Flutter 3.47.0, Go 1.26.6, GitHub Actions, SQLCipher 4.20.

**Spec:** `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`, этап 1 (D1–D5).

## Global Constraints

- Действуют `AGENTS.md` и `SPEC.md`. Поведение продукта и форматы данных не меняются.
- Ветка `chore/stage-1-green-main` создаётся от `docs/completion-design`, чтобы проект и план попали в `main` вместе с кодом.
- Push, PR, merge и закрытие PR dependabot — только после отдельного «да» владельца (задача 7).
- Хостинг не трогать: workflows `infrastructure.yml` и `deploy-cloud-server.yml` не запускать.
- Исключение аудита допустимо, только если исправления в upstream нет. Оно датируется и обосновывается в `docs/security/dependency-exceptions.md`.
- Нельзя отключать проверки и ослаблять тесты ради зелёного CI.
- TypeScript остаётся `~6.0.3`: с 7 не собираются SvelteKit (`typescript_compiler_api_missing`) и `svelte-check`.
- Любое изменение `Cargo.lock`, `Cargo.toml`, `rust-toolchain.toml` или `packages/crypto-core-lib/src/**/*.rs` требует пересборки WASM (раздел «Пересборка WASM»).
- Сообщения коммитов заканчиваются строкой `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Кэш, созданный прежней версией приложения** (SQLCipher 4.10): после обновления открывается, неотправленное не теряется. Тест в задаче 1.
2. **Пакет ключей, зашифрованный прежней версией HPKE** (0.14): новая версия его открывает. Тест в задаче 1.
3. **Пустой секрет JWT:** сервер возвращает ошибку при создании `JwtManager`, а не паникует и не подписывает пустым ключом. Тест в задаче 1.
4. **Первое открытие базы не удалось** (нет папки): следующее открытие по верному пути работает. Тест в задаче 2.
5. **Вход по паролю и приглашение с пересобранным WASM** на собранных образах: проверяет `bun run acceptance:smoke` в задаче 7.

## Что уже проверено до плана

Проверка шла во временной копии `main`, репозиторий не менялся.

- Версии из PR #171, `rusqlite` 0.43 и `cargo update` собираются, проходят clippy и все тесты Rust, включая 162 серверных с PostgreSQL 18. Проверено на Rust 1.99.0. **Rust 1.100.0 не проверялся**, возможны новые замечания clippy.
- После обновления `cargo audit --deny warnings` проходит ровно с пятью исключениями. Все 17 прежних исключений больше не нужны.
- `rusqlite` 0.41 аудит бы удовлетворил, но с `bundled-sqlcipher` он содержит уязвимую SQLite 3.53.4. Нужна 0.43 (SQLCipher 4.20, SQLite 3.54.1).
- JS-версии из PR #170 с TypeScript 6: `bun audit --production` чист, `svelte-check` без ошибок, сборка проходит. UI-тесты не запускались: не было нужной версии Chromium. Корневые `overrides` в этой пробе оставались старыми, поэтому `vite` 8.4.0 и `postcss` 8.5.33 ещё не проверены.
- Гонка SQLCipher есть и в новой версии: SQLite ставит `isInit = 1` до вызова `sqlcipher_extra_init`, а `sqlcipherCodecAttach` отвечает ошибкой, пока `sqlcipher_init` не выставлен. Это совпадает с текстом падения CI 29 ноября (`apply sqlcipher key`). На macOS гонка не воспроизвелась за 200 запусков ни на старой, ни на новой версии. Поэтому стресс-тест — только защита от регрессии, а исправление держится на порядке вызовов и запрете clippy.
- CI 29 ноября: sccache дал 0% попаданий для Rust, 4% всего, 2970 ошибок записи. Кэш репозитория занят на 9,3 из 10 ГБ.

## Пересборка WASM

Нужна в задачах 1 и 2, перед коммитом. Глобальные инструменты не меняются.

```bash
T=/private/tmp/kamori-stage1
cargo install wasm-bindgen-cli --version 0.2.130 --locked --root "$T/bindgen"   # один раз
export PATH="$T/bindgen/bin:$(dirname "$(rustup which --toolchain 1.100.0 rustc)"):$PATH"
CARGO_TARGET_DIR="$T/wasm" bun run wasm:build && bun run wasm:check
```

Версия `wasm-bindgen-cli` должна совпадать с `wasm-bindgen` в `Cargo.lock`. Если она отличается от 0.2.130, взять версию из lock. Ожидаемый итог: `Web crypto WASM check passed`.

## База для серверных тестов

Отдельный временный контейнер. Чужие контейнеры на машине не трогать.

```bash
podman run -d --rm --name kamori-stage1-db -e POSTGRES_USER=kamori -e POSTGRES_PASSWORD=kamori-ci \
  -e POSTGRES_DB=kamori_ci -p 127.0.0.1::5432 docker.io/library/postgres:18-alpine
export DATABASE_URL="postgres://kamori:kamori-ci@$(podman port kamori-stage1-db 5432)/kamori_ci"
# после работы: podman stop kamori-stage1-db
```

---

### Task 1: Rust — зависимости, toolchain и аудит (D1, D2)

**Files:**
- Create: `packages/crypto-core-lib/tests/storage_compat.rs`, `packages/crypto-core-lib/tests/fixtures/sqlcipher/cache-4.10.sqlite3`
- Modify: `Cargo.lock`, `packages/crypto-core-lib/Cargo.toml`, `apps/cloud-server/Cargo.toml`, `apps/cloud-server/src/platform/jwt.rs:59-66`, `apps/cloud-server/src/features/common/authz.rs:152`, `scripts/cargo-audit.sh`, `docs/security/dependency-exceptions.md`
- Modify (только номер 1.99.0 → 1.100.0): `rust-toolchain.toml`, `.github/workflows/{ci,release-clients,security-audit}.yml`, `apps/cloud-server/Dockerfile`, `packages/crypto-core-lib/cargokit.yaml`, `packages/crypto-core-lib/tests/check_native_tls.sh`, `tests/release-readiness/run-contention.sh`, `apps/web-frontend/README.md`
- Regenerate: `apps/web-frontend/src/lib/wasm/crypto-core-lib/`

**Interfaces:**
- Consumes: `RefreshCredentialStore::open(path, key: String, endpoint: &str, trusted_token: &str, account: &str) -> Result<Self>`, его метод `begin(&str)`, который для того же токена возвращает тот же `Uuid`; `CryptoEngine::{derive_account_recovery_keypair, decrypt_group_key_from_peer}`.
- Produces: `rusqlite` 0.43 для задачи 2. Сигнатура `JwtManager::new(&Config) -> Result<Self>` не меняется.

- [ ] **Step 1: До смены версий создать образец старого кэша**

Временным тестом на текущих зависимостях открыть `RefreshCredentialStore::open(path, "synthetic-cache-key".into(), "http://127.0.0.1:9", "T0", "alice")`, вызвать `begin("T0")`, напечатать UUID и закрыть хранилище. Файл базы сохранить как `tests/fixtures/sqlcipher/cache-4.10.sqlite3` (файла `-wal` рядом быть не должно), временный тест удалить. `.gitignore` скрывает `*.sqlite3`, поэтому добавить файл через `git add -f`.

- [ ] **Step 2: Написать тесты совместимости в `storage_compat.rs`**

```rust
use crypto_core_lib::{CryptoEngine, EncryptedGroupKey};

/// Пакет создан hpke 0.14.1 для ключа из мастер-ключа [7; 32], внутри ключ [9; 32].
#[test]
fn opens_key_package_sealed_by_hpke_0_14() {
    let recipient = CryptoEngine::derive_account_recovery_keypair(&[7; 32]);
    let package = EncryptedGroupKey {
        version: 1,
        encapsulated_key: hex::decode("3869f204a1ab16db8d05f43165f6cd5c47f6768eca0fb22f202b231f0afed77a").unwrap(),
        ciphertext: hex::decode("55d5e7a5b203e4222ebecd75358aad207fbdbf015d7e9262420ed18f53359f55c0de27e9cb93df310ac375d975a35a8e").unwrap(),
    };
    assert_eq!(
        CryptoEngine::decrypt_group_key_from_peer(&package, &recipient.private_key).unwrap(),
        [9; 32]
    );
}
```

Второй тест `opens_cache_created_by_sqlcipher_4_10` (под `#[cfg(feature = "sync-runtime")]`): скопировать образец во временный файл, открыть с теми же аргументами и проверить, что `begin("T0")` возвращает UUID из шага 1, записанный в тесте константой.

- [ ] **Step 3: Запустить на старых версиях**

Run: `cargo test -p crypto-core-lib --test storage_compat`
Expected: 2 passed. Это фиксирует исходное поведение.

- [ ] **Step 4: Добавить падающий тест в `apps/cloud-server/src/platform/jwt.rs`**

```rust
#[test]
fn jwt_manager_rejects_empty_secret() {
    let mut cfg = Config::load().expect("config");
    cfg.jwt_secret = String::new();
    assert!(JwtManager::new(&cfg).is_err());
}
```

Run: `cargo test -p cloud-server jwt_manager_rejects_empty_secret`
Expected: FAIL, сейчас пустой секрет принимается.

- [ ] **Step 5: Обновить зависимости и toolchain**

1. `gh pr diff 171 | git apply --3way`.
2. В `packages/crypto-core-lib/Cargo.toml`: `rusqlite = { version = "0.43", … }` с прежними features. Устаревший комментарий над строкой заменить: «Не ниже 0.43: сборки SQLCipher в 0.41 содержат SQLite 3.53.4, уязвимую к CVE-2026-119375» (на английском, как остальной файл).
3. В `apps/cloud-server/Cargo.toml` убрать feature `chrono` у `sqlx`: код сервера его не использует.
4. `cargo update`.
5. Заменить 1.99.0 на 1.100.0 в файлах из списка выше. В README web также обновить версию `wasm-bindgen`. Не трогать `docs/` и вымышленные данные в `scripts/web-crypto-wasm.test.mjs`.

Run: `rustup toolchain install 1.100.0 --profile minimal -c clippy -c rustfmt -c rust-src -c llvm-tools -t wasm32-unknown-unknown && git grep -n '1\.99\.0' -- ':!docs' ':!*.lock' ':!scripts/web-crypto-wasm.test.mjs' ':!apps/web-frontend/src/lib/wasm'`
Expected: поиск ничего не находит.

- [ ] **Step 6: Адаптировать код к `jsonwebtoken` 12**

`EncodingKey::from_secret` и `DecodingKey::from_secret` теперь возвращают `Result`. В `JwtManager::new` передать ошибку через `?`, в тестовом коде `authz.rs:152` использовать `.expect("test key")`. Новые замечания clippy 1.100, если появятся, исправить в коде, без `allow`.

- [ ] **Step 7: Проверить Rust целиком** (с базой из раздела выше)

Run: `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test -p crypto-core-lib --features frb && bash packages/crypto-core-lib/tests/check_native_tls.sh`
Expected: всё успешно, включая `storage_compat` и `jwt_manager_rejects_empty_secret`.

- [ ] **Step 8: Обновить исключения аудита**

В `scripts/cargo-audit.sh` удалить все 17 прежних `--ignore`, добавить пять: `RUSTSEC-2026-0387`, `RUSTSEC-2026-0620`, `RUSTSEC-2026-0542`, `RUSTSEC-2026-0543`, `RUSTSEC-2026-0555`. Комментарий про Tauri заменить ссылкой на документ.

В `dependency-exceptions.md` поставить `Last reviewed: 2026-12-03`, удалить разделы про GTK3 и `unic-*`, добавить (на английском):

| Исключение | Откуда | Почему допустимо | Когда убрать |
|---|---|---|---|
| 0387, `crypto-bigint` 0.5.5 | `opaque-ke` 4.0.1 → `elliptic-curve` 0.13 | Арифметика нужна кривым NIST. Сервер и все клиенты OPAQUE используют только `Ristretto255`; `p256`, `p384`, `p521` в `Cargo.lock` нет | Стабильный `opaque-ke` 5; пересмотреть в этапе 4 |
| 0620, `curve25519-dalek` 4.1.3 | `opaque-ke` 4.0.1 | В 4.0–4.1.3 AVX-512 включается только на nightly, Kamori собирается stable. Версия 5 обновлена до 5.1.0 | То же |
| 0543 и 0555, `chrono` и `chrono-tz` | `crypto-core-lib` (`pim.rs`), `object_store`, дерево `sqlx` | Не поддерживаются, уязвимость не заявлена | Часовые пояса в этапе 5: выбрать замену. `chrono` уйдёт полностью, когда его уберёт `object_store` |
| 0542, `humantime` | `object_store` | Не поддерживается, уязвимость не заявлена | Когда уберёт `object_store` |

Отдельно записать: исключение действует на ID целиком, поэтому при его пересмотре проверяются все версии пакета в `Cargo.lock`.

Run: `bash scripts/cargo-audit.sh; echo $?`
Expected: `0`. Если к этому дню появились новые ID, сначала искать обновление. Исключение добавлять только по правилу из Global Constraints.

- [ ] **Step 9: Пересобрать WASM и сделать коммит**

Run: команды из «Пересборка WASM», затем `node --test scripts/web-crypto-wasm.test.mjs`
Expected: `check passed`, тесты проходят.

```bash
git add -A && git commit -m "build: update Rust dependencies and clear the RustSec backlog"
```

---

### Task 2: Одна инициализация SQLCipher (D3)

**Files:**
- Create: `packages/crypto-core-lib/src/local_bridge_runner/sqlite.rs`, `packages/crypto-core-lib/clippy.toml`, `packages/crypto-core-lib/tests/sqlcipher_first_open.rs`
- Modify: `packages/crypto-core-lib/src/local_bridge_runner/mod.rs` (объявить модуль), `cache.rs:82,107,2002,2048`, `durability_tests.rs:52,270`, `packages/crypto-core-lib/src/frb_api/credential_tests.rs:337`, `packages/crypto-core-lib/tests/dav_conformance.rs` (одно разрешение в начале файла)
- Regenerate: WASM

**Interfaces:**
- Consumes: `rusqlite` 0.43 из задачи 1.
- Produces: `pub(crate) fn open_connection(path: impl AsRef<std::path::Path>) -> rusqlite::Result<rusqlite::Connection>` в `crate::local_bridge_runner::sqlite`.

- [ ] **Step 1: Запретить прямое открытие базы**

`packages/crypto-core-lib/clippy.toml`:

```toml
disallowed-methods = [
  { path = "rusqlite::Connection::open", reason = "use local_bridge_runner::sqlite::open_connection; SQLCipher must finish initialising first" },
  { path = "rusqlite::Connection::open_with_flags", reason = "use local_bridge_runner::sqlite::open_connection; SQLCipher must finish initialising first" },
]
```

Run: `cargo clippy -p crypto-core-lib --all-targets --features frb -- -D warnings`
Expected: FAIL, `use of a disallowed method` в файлах из списка.

- [ ] **Step 2: Написать тесты**

В `sqlite.rs`, модуль `tests`: `failed_open_does_not_block_next_open` — открытие файла в несуществующей папке возвращает `Err`, следующее открытие во временной папке возвращает `Ok`, на нём проходит `PRAGMA key` и создание таблицы.

В `tests/sqlcipher_first_open.rs` (под `#![cfg(feature = "sync-runtime")]`) — `parallel_first_opens_succeed`. Гонка возможна только при первом открытии в процессе, поэтому тест запускает сам себя 25 раз через `std::env::current_exe()` с аргументами `--exact parallel_first_opens_succeed --nocapture` и переменной `KAMORI_FIRST_OPEN_CHILD=1`. Дочерний процесс по общему `Barrier` из 16 потоков вызывает `RefreshCredentialStore::open` с разными путями и ключом `synthetic-cache-key`, все 16 результатов должны быть `Ok`. Родитель при неудаче печатает stderr ребёнка.

- [ ] **Step 3: Реализовать `open_connection`**

Под статическим `Mutex<bool>` при первом вызове открыть и закрыть `Connection::open_in_memory()`: этот вызов возвращается после `sqlcipher_extra_init`. Флаг ставится только после успеха, ошибка возвращается вызывающему, отравленный mutex восстанавливается через `into_inner`. Затем, уже без блокировки, открыть файл. Единственное `#[allow(clippy::disallowed_methods)]` в `src` стоит на этой функции. Комментарий объясняет порядок `isInit` и `sqlcipher_extra_init`.

- [ ] **Step 4: Перевести все вызовы из списка на `open_connection`**

В `tests/dav_conformance.rs` добавить `#![allow(clippy::disallowed_methods)]` с пояснением: внешний тест не видит `pub(crate)` и открывает базу уже после запуска моста.

- [ ] **Step 5: Проверить**

Run: `cargo clippy --workspace --all-targets -- -D warnings && cargo clippy -p crypto-core-lib --all-targets --features frb -- -D warnings && cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test -p dav-bridge-desktop`
Expected: всё успешно.

- [ ] **Step 6: Пересобрать WASM и сделать коммит**

```bash
git add -A && git commit -m "crypto-core-lib: initialise SQLCipher once before opening databases"
```

---

### Task 3: JavaScript и Bun (D1, D2)

**Files:**
- Modify: `package.json`, `apps/{web-frontend,admin-frontend,dav-bridge-desktop}/package.json`, `tests/acceptance/package.json`, `bun.lock`, `.github/dependabot.yml`
- Modify (только номер 1.4.3 → 1.4.5): `.github/workflows/{ci,release-clients,security-audit}.yml`, `apps/web-frontend/Dockerfile`, `apps/admin-frontend/Dockerfile`, `AGENTS.md`, `apps/web-frontend/README.md`, `apps/dav-bridge-desktop/README.md`

**Interfaces:** нет связей с другими задачами, кроме WASM из задач 1–2.

- [ ] **Step 1: Убедиться, что аудит падает**

Run: `bun audit --production`
Expected: 5 уязвимостей в `@sveltejs/kit` 3.1.0.

- [ ] **Step 2: Применить обновления**

`gh pr diff 170 | git apply --3way`, затем вернуть `"typescript": "~6.0.3"` в трёх приложениях; `@typescript/native` не менять. PR не меняет корневые `overrides`, и они удерживают старые версии: в `package.json` поставить `vite` 8.4.0 и `postcss` 8.5.33. Обновить номера Bun, выполнить `bun install`.

- [ ] **Step 3: Не предлагать TypeScript 7 каждую неделю**

В `.github/dependabot.yml` для `bun` добавить:

```yaml
    ignore:
      # SvelteKit and svelte-check still need the TypeScript 6 compiler API.
      - dependency-name: typescript
        update-types: ["version-update:semver-major"]
```

- [ ] **Step 4: Проверить**

Run: `bun install --frozen-lockfile && bun audit --production && bun run --cwd tests/acceptance playwright install chromium && bunx turbo run test build --filter=web-frontend --filter=admin-frontend --filter=dav-bridge-desktop && node --test scripts/frontend-server.test.mjs && git grep -n '1\.4\.3' -- ':!docs' ':!*.lock'`
Expected: `No vulnerabilities found`, тесты и сборка успешны, последний поиск пуст (его код выхода 1 — норма).

- [ ] **Step 5: Коммит**

```bash
git add -A && git commit -m "build: update JavaScript dependencies and Bun, keep TypeScript 6"
```

---

### Task 4: Mobile — Flutter и Gradle (D1)

**Files:**
- Modify: `apps/dav-bridge-mobile/pubspec.yaml`, `pubspec.lock`, `android/settings.gradle.kts`, `android/gradle/wrapper/gradle-wrapper.properties`

**Interfaces:** нет.

- [ ] **Step 1: Применить обновления**

`for n in 159 168 169; do gh pr diff $n | git apply --3way; done`. Итог: `crypto` 3.0.8, `device_calendar_plus` 0.8.1, `device_calendar_plus_android` 0.7.2, `flutter_riverpod` 3.5.0, AGP 9.5.3, Gradle 9.9.2. Flutter остаётся 3.47.0.

- [ ] **Step 2: Проверить**

Run: `cd apps/dav-bridge-mobile && flutter pub get && flutter analyze && flutter test && git diff --exit-code pubspec.lock`
Expected: без замечаний, тесты успешны, lock не меняется повторно.

- [ ] **Step 3: Собрать приложения с настоящим Rust core**

Run: `flutter build apk --release --dart-define=KAMORI_USE_MOCK_RUST=false && flutter build ios --release --no-codesign`
Expected: обе сборки успешны. Если на машине нет нужного SDK, записать это и опереться на задания `android` и `ios` в CI (задача 7).

- [ ] **Step 4: Коммит**

```bash
git add -A && git commit -m "mobile: update Flutter plugins, Gradle and the Android plugin"
```

---

### Task 5: Actions, Go, edge и кэш CI (D1, D4)

**Files:**
- Modify: `.github/workflows/*.yml`, `infra/go.mod`, `infra/go.sum`, `infra/toolchain_test.go`, `deploy/edge/Dockerfile`

**Interfaces:** нет.

- [ ] **Step 1: Написать падающие проверки в `infra/toolchain_test.go`**

В `TestInfrastructureWorkflowUsesReviewedPulumiAction` заменить закреплённую версию на `pulumi/actions@96c7761824268174e0d2a4e8c7d75671eebd24a7 # v7.1.0`.

Добавить `TestWorkflowsDoNotUseCompilerCache`: для `ci.yml` и `release-clients.yml` текст в нижнем регистре не содержит `sccache`. Сообщение об ошибке: `GitHub cache limits made sccache miss every Rust compilation`.

Run: `cd infra && go test ./...`
Expected: FAIL в обоих тестах.

- [ ] **Step 2: Применить обновления**

`for n in 166 142 160; do gh pr diff $n | git apply --3way; done`. Итог: семь Actions по SHA, пять модулей Go, Caddy 2.11.9. Перед коммитом открыть страницы релизов `pulumi/actions` v7.1.0 и `docker/login-action` v4.8.0 и убедиться, что SHA соответствуют тегам, а входы, которые мы используем, не изменились.

- [ ] **Step 3: Убрать sccache из CI**

Из трёх заданий `ci.yml` (`rust`, `android`, `ios`) и трёх заданий `release-clients.yml` удалить `RUSTC_WRAPPER`, `SCCACHE_GHA_ENABLED` и шаг `mozilla-actions/sccache-action`. Если после этого блок `env` пуст, удалить и его. `Swatinem/rust-cache` с `cache-targets: false` остаётся. Локальный `scripts/cargo-with-sccache.sh` не менять.

- [ ] **Step 4: Проверить и сделать коммит**

Run: `cd infra && go mod verify && test -z "$(gofmt -l .)" && go vet ./... && go test ./... && cd .. && bash scripts/ci/detect-affected.test.sh && podman build -f deploy/edge/Dockerfile -t kamori/edge:stage1 .`
Expected: всё успешно.

```bash
git add -A && git commit -m "ci: update pinned actions and drop the ineffective compiler cache"
```

---

### Task 6: Честные формулировки (D5)

**Files:**
- Modify: `docs/whitepapers/security-and-privacy.md`, `security-and-privacy.ru.md`, `mobile-system-integration.md`, `mobile-system-integration.ru.md`

**Interfaces:** нет.

- [ ] **Step 1: Английский `security-and-privacy.md`**

В «The promise» фразу «It does not receive the content keys required to read that material.» заменить на:

> A server that follows the protocol does not receive the content keys required to read that material. Protection from a malicious server is not complete yet; see [the current limitation](#current-limitation-who-keys-are-encrypted-for).

Перед «Recovery is your responsibility» добавить:

> ## Current limitation: who keys are encrypted for
>
> Clients encrypt space keys for your other devices and for members using public keys supplied by the Kamori server. When a browser approves a desktop sign-in, it encrypts the account master key for a key that also comes from the server. Clients cannot yet check on their own that these keys belong to the devices and people you expect.
>
> Someone who only copies the server's database or stored files still gets ciphertext. A malicious or taken-over server could do more: name its own key as a recipient and read the data that key unlocks. Clients also cannot yet prove that the server has shown them the complete history.
>
> A new protocol that closes this gap is planned. Until it ships, do not rely on Kamori to protect content from an attacker who controls the server.

В «Optional plaintext projections» после списка адаптеров добавить:

> On iOS, Kamori does not yet choose where the system calendar is created. If iCloud calendars are active, the Kamori calendar is currently created in iCloud, and Apple stores the copied events. Leave calendar integration off if you do not want this.

В «What Kamori does not claim» первым пунктом добавить: `no protection yet from a malicious or compromised Kamori server;`

- [ ] **Step 2: Русский `security-and-privacy.ru.md`**, те же четыре места

Фразу «Ключей для чтения содержимого у сервиса нет.» заменить на:

> Сервер, который соблюдает протокол, не получает ключей для чтения содержимого. Защита от вредоносного сервера пока неполная, см. [текущее ограничение](#текущее-ограничение-для-кого-шифруются-ключи).

> ## Текущее ограничение: для кого шифруются ключи
>
> Клиенты шифруют ключи пространств для других ваших устройств и участников публичными ключами, которые сообщает сервер Kamori. Когда браузер подтверждает вход на desktop, он шифрует главный ключ аккаунта для ключа, который тоже пришёл от сервера. Проверить самостоятельно, что эти ключи принадлежат нужным людям и устройствам, клиенты пока не могут.
>
> Тот, кто только скопировал базу или файлы сервера, получит шифротекст. Вредоносный или захваченный сервер способен на большее: назвать получателем свой ключ и прочитать данные, которые этот ключ открывает. Клиенты также пока не могут доказать, что сервер показал им всю историю.
>
> Новый протокол, который закроет этот пробел, запланирован. До его выхода не рассчитывайте, что Kamori защитит содержимое от того, кто управляет сервером.

> На iOS Kamori пока не выбирает, где создаётся системный календарь. Если включены календари iCloud, календарь Kamori сейчас создаётся в iCloud, и копии событий хранит Apple. Если вам это не подходит, не включайте интеграцию календаря.

Первый пункт списка «Чего Kamori не обещает»: `защиту от вредоносного или взломанного сервера Kamori (пока);`

- [ ] **Step 3: Абзац про iCloud в оба `mobile-system-integration`**

Тот же абзац на языке документа добавить в «Important privacy boundary» и «Важная граница приватности».

- [ ] **Step 4: Проверить и сделать коммит**

Run: `rg -c 'iCloud' docs/whitepapers/{security-and-privacy,mobile-system-integration}{,.ru}.md && rg -n '^## (Current limitation|Текущее ограничение)' docs/whitepapers`
Expected: iCloud есть во всех четырёх файлах, раздел об ограничении — в двух. Прочитать изменённые места целиком и убедиться, что соседний текст им не противоречит.

```bash
git add -A && git commit -m "docs: state current server-trust and iCloud limits"
```

---

### Task 7: Проверка ветки и слияние

**Files:** новых нет, только исправления найденного.

- [ ] **Step 1: Полная локальная проверка** (с базой из раздела выше)

Run: `bun run verify && bash scripts/cargo-audit.sh && bun audit --production && bun run acceptance:smoke`
Expected: всё успешно. После проверки: `bun run acceptance:down` и `podman stop kamori-stage1-db`.

- [ ] **Step 2: Показать владельцу итог и получить «да» на push, PR и слияние**

- [ ] **Step 3: Отправить ветку, открыть PR в `main`, запустить полный CI**

Run: `git push -u origin chore/stage-1-green-main && gh pr create --base main && gh workflow run ci.yml --ref chore/stage-1-green-main && gh workflow run security-audit.yml --ref chore/stage-1-green-main`
Expected: на одном коммите успешны `CI required` и оба задания `Dependency security audit`. Запуск вручную проверяет все части проекта, а не только изменённые. Описание PR заканчивается строкой `🤖 Generated with [Claude Code](https://claude.com/claude-code)`.

- [ ] **Step 4: Сравнить время CI**

Записать в PR время заданий `Rust workspace`, `Android native package` и `iOS native package` рядом с запуском 46260664232 (11,5, 13 и 7,5 минуты). Если без sccache любое из них дольше больше чем на 3 минуты, сообщить владельцу.

- [ ] **Step 5: Слить и проверить `main`**

После слияния дождаться успеха `CI` и `Dependency security audit` на коммите в `main`. Затем закрыть оставшиеся открытыми PR 142, 159–163, 166 и 168–171 с комментарием, в каком PR их изменения попали в `main`. Для #170 указать, что TypeScript 7 отложен.

**Готово, когда:** CI и аудит зависимостей успешны на одном коммите `main`, а оба whitepaper (EN/RU) содержат текст из задачи 6.
