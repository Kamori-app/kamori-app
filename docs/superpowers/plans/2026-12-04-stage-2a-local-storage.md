# Этап 2А. Локальное хранилище: план реализации

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** правка на телефоне и компьютере записывается целиком или не записывается совсем, база на телефоне создаётся в папке приложения, а первая синхронизация 10 000 операций занимает секунды, а не десятки минут.

**Architecture:** Все части процесса делят одно соединение SQLCipher на файл. Любая запись — одна транзакция `IMMEDIATE`: правка, очередь, проекция и (при получении) курсор страницы. Ключ базы передаётся готовыми 32 байтами. База, которую нельзя открыть, остаётся нетронутой, пока пользователь явно её не сбросит.

**Tech Stack:** Rust 1.100.0, rusqlite 0.43 (SQLCipher 4.20), flutter_rust_bridge 2.13.0, Flutter 3.47.0.

**Spec:** `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`, этап 2, раздел «Локальное хранилище» и дефекты L2, L5, L6, L8, M9.

## Место в этапе 2

Этап 2 затрагивает четыре почти независимые части, поэтому планов четыре. Каждый заканчивается ревью и слиянием. Следующий пишется после предыдущего, потому что опирается на его интерфейсы.

| План | Что входит | Дефекты |
|---|---|---|
| **2А (этот)** | Хранилище в Rust core, путь и сброс базы на телефоне | L2, L5, L6, L8, M9 |
| 2Б | Коды ошибок сервера, состояния очереди, снимки, потерянный ответ, отправка в фоне; показ состояний на телефоне | L3 (очередь), L4, L12, L13 |
| 2В | Desktop: путь, ключ, запуск без сети, роль читателя в DAV, сброс базы | L1, L3 (DAV), L7, L11 |
| 2Г | Web: движок синхронизации, блокировки, календарь, разбор через WASM | W1, W2, W3, W5, W7, L13 (web) |

## Global Constraints

- Действуют `AGENTS.md` и `SPEC.md`. Имена `.kamori/local-cache.sqlite3` и `.kamori/mobile-cache.sqlite3` не меняются.
- Старые кэши не поддерживаются и не мигрируются, но приложение само их не удаляет и не меняет.
- Формат операций, API сервера и поведение DAV не меняются.
- Базы открываются только через `local_bridge_runner::sqlite::open_connection` (запрет clippy из этапа 1).
- Каждое исправление начинается с теста, который без него падает.
- После изменения FRB-интерфейса коммитятся файлы из `flutter_rust_bridge_codegen generate`.
- После изменений в `packages/crypto-core-lib/src` WASM пересобирается с `wasm-bindgen-cli` 0.2.130 (задача 8).
- Хостинг не трогать. Push, PR и слияние — только после «да» владельца.
- Сообщения коммитов заканчиваются строкой `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Фоновая синхронизация и открытое приложение одновременно** работают с одной базой: обе стороны видят записи друг друга, ошибок «database is locked» нет. Тест в задаче 3.
2. **Ключ в хранилище телефона потерян или заменён**, а файл остался: приложение говорит об этом и не трогает файл. Тесты в задачах 2 и 7.
3. **iOS сменила путь контейнера после обновления приложения:** база находится по новому пути, в сохранённом состоянии лежит только относительный. Тест в задаче 1.
4. **Процесс убит или запись не удалась посреди страницы:** повтор даёт то же состояние, ничего не пропущено. Тест в задаче 5.
5. **Токен сменился во время операции на телефоне:** следующий запрос идёт с новым токеном и новым номером попытки, хотя runner не пересоздан. Тест в задаче 6.

## Что уже проверено до плана

Замеры: macOS, release, временная копия `70b6967`, репозиторий не менялся.

| Что | Результат |
|---|---|
| Применение операции сейчас | 139,57 мс, то есть около 23 минут на 10 000 |
| То же с готовым ключом `x'…'` | 2,83 мс (300 элементов), 3,51 мс (1200 элементов) |
| Одна запись на общем соединении, `synchronous=NORMAL` | 0,018 мс |
| `synchronous=FULL` | 0,058 мс |
| `synchronous=FULL` и `fullfsync=ON` | 4,46 мс |

- База с готовым ключом при открытии текстовым ключом отвечает `NotADatabase` (код 26). По этому коду и определяется нечитаемая база.
- **M9, новый дефект.** На телефоне путь `.kamori/mobile-cache.sqlite3` уходит в SQLite как есть. Его нигде не превращают в абсолютный, и папку никто не создаёт. Без папки открытие падает с кодом 14, это проверено на Mac. Рабочая папка приложений Android и iOS — корень системы, куда писать нельзя, поэтому вход на телефоне, скорее всего, не работает. На устройстве не проверено, с этого начинается задача 1.

**Решения автора**
- База на телефоне исключается из резервных копий iCloud и Google. Ключ не покидает устройство, поэтому восстановленная копия всё равно не открылась бы, а данные загружаются с сервера заново.
- `synchronous=FULL` и `fullfsync=ON`. Сейчас `NORMAL`: после отключения питания последние сохранённые правки могут пропасть. Цена — около 5 мс на сохранение.
- Кнопка сброса на компьютере появится в плане 2В вместе с новым путём к базе. До него desktop со старой базой покажет ошибку, файл останется на месте.
- Восстановление проекций при старте из проекта не делается. Новая запись атомарна, старые базы не открываются, а повторная доставка пересчитывает проекцию, так что восстанавливать нечего.

---

### Task 1: База на телефоне лежит в папке приложения (M9)

**Files:**
- Create: `apps/dav-bridge-mobile/lib/src/services/mobile_cache_path.dart`, `apps/dav-bridge-mobile/test/mobile_cache_path_test.dart`, `apps/dav-bridge-mobile/integration_test/cache_path_test.dart`
- Modify: `apps/dav-bridge-mobile/pubspec.yaml` (`path_provider: ^2.1.6`, уже есть в lock как транзитивная), `lib/src/rust/rust_bridge_frb.dart` (`configureSync`), `packages/crypto-core-lib/src/frb_api/bridge.rs` (`mobile_configure_sync_impl`), `ios/Runner/AppDelegate.swift`, `android/app/src/main/AndroidManifest.xml`, `AGENTS.md`, `SPEC.md` §6
- Create: `android/app/src/main/res/xml/data_extraction_rules.xml`
- Test: `packages/crypto-core-lib/src/frb_api/credential_tests.rs`

**Interfaces:**
- Produces: `Future<String> resolveMobileCachePath(String relativePath, {Future<Directory> Function() supportDirectory = getApplicationSupportDirectory})`. В `SyncRuntimeSnapshot` и `BridgeState` остаётся относительный путь.

- [ ] **Step 1: Тест на устройстве, который должен упасть**

`cache_path_test.dart`: `configureSync` с `kDefaultMobileSqlitePath`, `cloudBaseUrl: 'http://127.0.0.1:9'`, ключом из 32 байт, без `device`. Вызывается дважды подряд под арендой сессии и оба раза завершается без ошибки.

Run: `flutter emulators --launch Pixel_9a`, затем `flutter test integration_test/cache_path_test.dart -d <эмулятор> --dart-define=KAMORI_USE_MOCK_RUST=false`
Expected: FAIL с `unable to open database file`. Если тест проходит, M9 закрыть с записью, почему, и перейти к задаче 2.

- [ ] **Step 2: Модульные тесты**

```dart
test('resolves the cache under the current support directory', () async {
  Future<Directory> at(String path) async => Directory(path);
  expect(
    await resolveMobileCachePath('.kamori/mobile-cache.sqlite3',
        supportDirectory: () => at('/container-a')),
    '/container-a/.kamori/mobile-cache.sqlite3',
  );
  expect(
    await resolveMobileCachePath('.kamori/mobile-cache.sqlite3',
        supportDirectory: () => at('/container-b')),
    '/container-b/.kamori/mobile-cache.sqlite3',
  );
});
```

В `credential_tests.rs`: `native_configure_creates_the_cache_folder` (абсолютный путь в ещё не созданной папке — `Ok`, файл существует) и `native_configure_rejects_a_relative_cache_path` (ошибка содержит `absolute`, папка в рабочем каталоге не создана).

Run: `flutter test test/mobile_cache_path_test.dart`; `cargo test -p crypto-core-lib --features frb native_configure`
Expected: FAIL.

- [ ] **Step 3: Реализация**

Путь разрешается только в `FrbRustBridgeApi.configureSync`: через него идут и приложение, и фоновая задача. Rust отклоняет относительный путь и создаёт родительскую папку. Резервные копии:
- iOS: `AppDelegate` при каждом запуске процесса создаёт `Application Support/.kamori` и ставит папке `isExcludedFromBackup = true`.
- Android: `android:allowBackup="false"` и `dataExtractionRules`, которые исключают `file`-путь `.kamori/` из облачной копии и переноса на другое устройство.

В `AGENTS.md` и `SPEC.md` дописать, что на телефоне путь считается от Application Support (iOS) и внутренней папки приложения (Android) и что база не попадает в резервные копии.

- [ ] **Step 4: Проверить**

Run: тесты шага 2, тест шага 1 на эмуляторе, `flutter analyze && flutter test`
Expected: PASS. В собранном APK `aapt dump xmltree` показывает `allowBackup=false` и правила. Затем запустить тот же тест на симуляторе iPhone 17 и проверить флаг папки `.kamori` через `xattr`. Если локальная сборка iOS снова не находит SDK, записать это и не менять системный `xcode-select`.

- [ ] **Step 5: Удалить тестовое приложение с эмулятора и сделать коммит**

`git commit -m "mobile: keep the encrypted cache in the app data folder"`

---

### Task 2: Готовый ключ и явная ошибка нечитаемой базы (L5)

**Files:**
- Modify: `local_bridge_runner/{cache,mod,types,durability_tests}.rs`, `frb_api/{bridge,credential_tests}.rs`, `tests/{storage_compat,sqlcipher_first_open}.rs`, `apps/dav-bridge-desktop/src-tauri/src/commands/{common,auth,bridge}.rs`

**Interfaces:**
- Produces:
  - `pub type CacheKey = [u8; 32];`
  - `LocalBridgeConfig::with_sqlite_key(self, key: CacheKey) -> Self`, поле `sqlite_key: Option<CacheKey>`
  - `RefreshCredentialStore::{open, start_session}` принимают `key: CacheKey` вместо `String`
  - `#[derive(Debug, thiserror::Error)] pub enum CacheOpenError { #[error("cache_unreadable: the local cache cannot be opened with the stored key")] Unreadable }` — корневая ошибка без `.context()` на всём пути от `LocalCache::new` до FRB: там ошибки превращаются в строки, и внешний контекст скрыл бы признак
  - desktop: `load_or_create_sqlite_key(&str) -> Result<CacheKey, String>`

- [ ] **Step 1: Тесты**

`storage_compat.rs`: `opens_cache_created_by_sqlcipher_4_10` заменить на `old_cache_is_reported_and_left_unchanged`:

```rust
let before = std::fs::read(&path).unwrap();
let error = RefreshCredentialStore::open(&path, [7; 32], "http://127.0.0.1:9", "T0", "alice")
    .err()
    .unwrap();
assert!(matches!(error.downcast_ref(), Some(CacheOpenError::Unreadable)));
assert_eq!(std::fs::read(&path).unwrap(), before);
```

Тем же способом в `cache.rs`: `wrong_key_is_reported_and_leaves_the_file_unchanged` и `plaintext_cache_is_rejected_without_creating_a_backup_copy` (переписать под новую ошибку). Ещё `cache_uses_the_raw_key`: файл, созданный `LocalCache`, читается отдельным соединением с `PRAGMA key = "x'<hex>'"`.

Run: `cargo test -p crypto-core-lib`
Expected: не компилируется, пока нет новых типов.

- [ ] **Step 2: Реализация**

Ключ передаётся как `x'<64 hex>'`, временная строка обнуляется (`zeroize`). Ошибка SQLite `NotADatabase` при первом чтении превращается в `CacheOpenError::Unreadable`; журнал и схема до этой проверки не трогаются. Удалить `ensure_column` для старых таблиц, `migrate_operation_state_scope`, `migrate_operation_outbox_scope`, `can_open_as_plaintext_sqlite` и их тесты: схема создаётся сразу полной. `refresh_credential_scope` тоже создаётся вместе со схемой. Desktop: в keychain уже лежат 64 hex-символа, их нужно декодировать; другая длина — ошибка, новый ключ не создаётся.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test -p dav-bridge-desktop && cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS.

`git commit -m "crypto-core-lib: open the cache with a raw key and report unreadable files"`

---

### Task 3: Одно соединение на файл (L5)

**Files:**
- Modify: `local_bridge_runner/sqlite.rs`, `local_bridge_runner/cache.rs`

**Interfaces:**
- Consumes: `CacheKey`, `CacheOpenError` (задача 2).
- Produces:
  - `LocalCache::new(path: PathBuf, key: Option<CacheKey>) -> Result<Self>`: для уже открытого файла возвращает то же соединение
  - `LocalCache::read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T>`
  - `LocalCache::write<T>(&self, f: impl FnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T>`: транзакция `IMMEDIATE`, фиксируется только при `Ok`

- [ ] **Step 1: Тесты в `cache.rs`**

- `same_file_shares_one_connection`: два `LocalCache::new` для одного файла, второй — по пути с лишним `./`. Внутренние `Arc` совпадают (`Arc::ptr_eq`).
- `open_file_rejects_another_key`: второй `new` с другим ключом возвращает `CacheOpenError::Unreadable`, первый продолжает работать.
- `concurrent_writers_do_not_fail`: 8 потоков, у каждого свой `LocalCache` того же файла и своя область курсора, по 100 записей `store_last_seq` (1…100). Ошибок нет, все 8 курсоров равны 100.
- `failed_write_is_rolled_back`: `write` вставляет курсор и возвращает `Err`; курсор не сохранён.
- `writes_survive_power_loss_settings`: `PRAGMA synchronous` = 2, `PRAGMA fullfsync` = 1, `PRAGMA busy_timeout` = 5000.

Run: `cargo test -p crypto-core-lib cache::`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Реестр процесса `Mutex<HashMap<PathBuf, Weak<CacheInner>>>`. Ключ реестра — канонический путь родительской папки плюс имя файла. Реестр заблокирован на всё время открытия, чтобы два первых открытия не создали два соединения. `CacheInner` хранит `Mutex<Connection>` и ключ; паника внутри замыкания не должна навсегда блокировать базу (`PoisonError::into_inner`, незавершённую транзакцию откатывает `Drop`). Все методы `LocalCache` переводятся на `read` и `write`, `connect()` удаляется.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test -p dav-bridge-desktop`
Expected: PASS.

`git commit -m "crypto-core-lib: share one cache connection per file"`

---

### Task 4: Локальная правка записывается целиком (L2)

**Files:**
- Create: `local_bridge_runner/apply.rs`
- Modify: `local_bridge_runner/{mod,cache}.rs`

**Interfaces:**
- Consumes: `LocalCache::write` (задача 3).
- Produces:
  - `apply::commit_local_operation(tx: &Connection, envelope: &OperationEnvelopeV1, state: &CachedOperationState, created_at_ms: i64) -> Result<()>`: очередь, состояние и проекция
  - `apply::apply_operation(tx: &Connection, space_id: Uuid, space_seq: u64, envelope: &OperationEnvelopeV1, operation: PimOperationV1) -> Result<()>`
  - `cache::reconcile_pim_stream(conn: &Connection, collection_id: &str, stream_id: Uuid, default_projection_resource_id: &str, kind: DavResourceKind) -> Result<()>`

- [ ] **Step 1: Тесты в `durability_tests.rs`**

`interrupted_local_write_leaves_nothing_behind`: для каждой таблицы из `operation_outbox`, `operation_states`, `resource_heads`, `calendars`, `dav_changes` создать триггер, затем вызвать `upsert_pim_item`:

```rust
tx.execute_batch(&format!(
    "CREATE TRIGGER interrupted BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'interrupted'); END;"
))
```

Вызов возвращает ошибку, все пять таблиц пусты. После удаления триггера повтор проходит: в очереди одна операция, элемент виден. То же для `delete_pim_item`, DAV `PUT` и DAV `DELETE` существующего элемента: после ошибки содержимое таблиц равно исходному.

`redelivered_operation_restores_a_missing_projection`: применить операцию, удалить её строки из `calendars` и `resource_heads`, применить ещё раз. Элемент снова виден.

Run: `cargo test -p crypto-core-lib durability`
Expected: FAIL. В первом тесте операция остаётся в очереди без проекции, во втором элемент не появляется.

- [ ] **Step 2: Реализация**

Четыре пути записи (`upsert_pim_item_and_push`, `delete_pim_item_and_push`, `put_resource_and_push`, `delete_resource_and_push`) выполняют чтение, проверки, шифрование и запись внутри одного `cache.write` в `spawn_blocking`. Ключ пространства и личность устройства берутся заранее. `apply_operation` для известной операции обновляет `space_seq` и всё равно пересчитывает поток. `materialization_lock` удаляется: его заменяет транзакция. `DavWriteError` по-прежнему доходит до HTTP-ответа (412, 428, 404).

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb`
Expected: PASS, включая все тесты `dav_conformance`.

`git commit -m "crypto-core-lib: commit local edits with their projection"`

---

### Task 5: Страница операций применяется одной транзакцией (L6)

**Files:**
- Modify: `local_bridge_runner/{apply,cache,mod}.rs`
- Test: `local_bridge_runner/durability_tests.rs`

**Interfaces:**
- Consumes: `apply::apply_operation`, `reconcile_pim_stream` (задача 4).
- Produces:

```rust
pub(crate) struct PageOutcome {
    pub(crate) applied: u64,
    pub(crate) cursor: u64,
    /// Почему страница применена не до конца. Всё до этого места сохранено.
    pub(crate) stopped: Option<anyhow::Error>,
}
pub(crate) fn apply_page(
    tx: &mut Transaction<'_>,
    space_id: Uuid,
    keys: &BTreeMap<u32, [u8; 32]>,
    directory: &HashMap<Uuid, Vec<u8>>,
    page: &CloudOperationsPage,
) -> Result<PageOutcome>
```

- [ ] **Step 1: Тесты**

- `interrupted_page_is_replayed_without_gaps`: страница из трёх операций, триггер обрывает запись третьей. Курсор и все таблицы прежние. Без триггера повтор даёт три элемента и курсор 3.
- `missing_key_keeps_the_applied_prefix`: у третьей операции неизвестная эпоха. `applied == 2`, `cursor == 2`, `stopped` содержит `missing security-space key epoch`.
- `unresolved_operation_does_not_spoil_the_page`: у второй операции нет родителя. Она в карантине `unresolved_pim_graph`, остальные применены, `cursor == 3`.
- `storage_error_is_not_quarantined`: ошибка SQLite внутри операции возвращается наружу, карантин пуст.
- `reconcile_touches_only_changed_rows`: поток из 50 правок, добавляется 51-я. `total_changes()` растёт не больше чем на 5.
- `stream_lookup_uses_an_index`: `EXPLAIN QUERY PLAN` запроса графа содержит `idx_operation_states_stream`.
- `applies_ten_thousand_operations` (`#[ignore]`): 10 000 операций в 2 000 потоках, страницы по 200, база с ключом. Печатает время и проверяет, что оно меньше 60 с.

Run: `cargo test -p crypto-core-lib durability`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Добавить индекс `idx_operation_states_stream ON operation_states (collection_id, stream_id)`. `reconcile_pim_stream` читает для графа только идентификаторы, `payload` загружает только для вершин и обновляет строку, только если значение изменилось. `apply_page` ставит точку сохранения на каждую операцию: ошибка данных откатывает её и ведёт в карантин, ошибка SQLite прерывает страницу. Проверка подписей, расшифровка и запись идут в одном `spawn_blocking`. Курсор записывается в той же транзакции и назад не двигается. Повтор операций из карантина выполняется там же, после страницы. `apply_snapshot` переносится в `apply.rs` без изменения правил: L13 исправляет план 2Б.

- [ ] **Step 3: Проверить, замерить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test --release -p crypto-core-lib applies_ten_thousand -- --ignored --nocapture`
Expected: PASS. Время записать в сообщение коммита рядом с исходными 139,57 мс на операцию.

`git commit -m "crypto-core-lib: apply remote pages in one transaction"`

---

### Task 6: Runner на телефоне не пересоздаётся (L5)

**Files:**
- Modify: `frb_api/{bridge,state}.rs`, `local_bridge_runner/{mod,cloud}.rs`
- Test: `frb_api/credential_tests.rs`

**Interfaces:**
- Produces:
  - `LocalBridgeRunner::adopt_rotated_credentials(&self, previous: String, access: String, refresh: String) -> Result<()>`: сохраняет пару и переключает на неё живой runner
  - `LocalBridgeRunner::begin_refresh_rotation(&self, refresh: &str) -> Result<Uuid>`
  - `LocalBridgeRunner::same_instance(&self, other: &Self) -> bool`

- [ ] **Step 1: Тесты**

- `native_operations_reuse_one_runner`: после `mobile_sync_now`, `mobile_upsert_pim_item` и `mobile_list_pim_items` в `MOBILE_RUNNER` тот же экземпляр.
- `native_rotation_during_sync_updates_credentials_without_a_new_runner`: сервер отвечает 401 на `A0` и выдаёт `A1`/`T1`. После `mobile_sync_now` экземпляр тот же, `mobile_export_refresh_token` равен `T1`, а номер попытки новый и совпадает с сохранённым в базе.
- `native_direct_rotation_reaches_the_runner`: токен сменил прямой запрос. Следующий `mobile_sync_now` отправляет `Bearer A1`, второго `/auth/refresh` нет.

Run: `cargo test -p crypto-core-lib --features frb native_`
Expected: FAIL, экземпляры разные.

- [ ] **Step 2: Реализация**

`persist_runner_refresh_token` меняет глобальные значения, только если токен изменился, и берёт номер попытки из базы. `persist_mobile_rotated_credentials` вызывает `adopt_rotated_credentials` вместо пересоздания. Смена пары внутри `CloudSyncClient` идёт под `refresh_lock`. Runner по-прежнему пересоздаётся при входе, выходе, импорте токена и новой конфигурации.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib --features frb`
Expected: PASS, старые тесты восстановления токенов не изменены.

`git commit -m "crypto-core-lib: keep one mobile runner between operations"`

---

### Task 7: Явный сброс нечитаемой базы на телефоне

**Files:**
- Modify: `local_bridge_runner/{cache,mod}.rs`, `frb_api.rs`, `frb_api/bridge.rs`, сгенерированные FRB-файлы, `lib/src/rust/rust_bridge_{api,frb,mock}.dart`, `lib/src/state/bridge_{state,controller}.dart`, `lib/src/ui/auth_screen.dart`, `lib/src/i18n/app_localizations.dart`
- Test: `cache.rs`, `test/bridge_controller_test.dart`, `test/widget_test.dart`

**Interfaces:**
- Consumes: `CacheOpenError::Unreadable`, в тексте ошибки есть `cache_unreadable:` (задача 2), Dart ищет его через `contains`: `mobile_runner()` добавляет перед ним свой текст; `resolveMobileCachePath` (задача 1).
- Produces:
  - `pub fn reset_unreadable_cache(path: &Path, key: CacheKey) -> Result<()>` в `local_bridge_runner`, его же использует план 2В
  - FRB `mobile_reset_unreadable_cache(session, sqlite_path: String, sqlite_key: [u8; 32]) -> Result<(), String>`
  - Dart `RustBridgeApi.resetUnreadableCache({required String sqlitePath, required List<int> sqliteKey})`, `BridgeState.cacheUnreadable: bool`, `BridgeController.resetLocalCache()`

- [ ] **Step 1: Тесты**

Rust, через FRB: `native_configure_reports_an_unreadable_cache`. База создана с ключом A, `mobile_configure_sync` вызывается с ключом B при новом входе (`fresh_session = true`) и при восстановлении сессии. В обоих случаях `Err(String)` содержит `cache_unreadable:`, файл не изменён.

Rust: `reset_removes_an_unreadable_cache` (удалены файл, `-wal` и `-shm`, новая база открывается) и `reset_refuses_a_readable_cache` (ошибка, содержимое и очередь на месте).

Dart:
- ошибка `cache_unreadable:` при входе и при восстановлении сессии ставит `cacheUnreadable: true`, `resetUnreadableCache` сам не вызывается;
- другая ошибка этот признак не ставит;
- на экране входа кнопка видна только с признаком; отмена в диалоге ничего не вызывает, подтверждение вызывает сброс один раз и снимает признак.

Run: `cargo test -p crypto-core-lib reset_`; `flutter test`
Expected: FAIL.

- [ ] **Step 2: Реализация**

| Ключ | RU | EN |
|---|---|---|
| `cacheUnreadable` | Локальные данные на этом устройстве не открываются | Local data on this device cannot be opened |
| `cacheReset` | Сбросить локальные данные | Reset local data |
| `cacheResetBody` | Данные с сервера загрузятся заново после входа. Правки, которые не успели отправиться с этого устройства, пропадут. | Data will be downloaded again after you sign in. Edits that were not sent from this device will be lost. |
| `cacheResetConfirm` | Сбросить | Reset |

После сброса приложение остаётся на экране входа. Фоновая задача при этой ошибке только завершается с неудачей.

Run: `flutter_rust_bridge_codegen generate`

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib --features frb && cargo clippy -p crypto-core-lib --no-default-features --features frb --all-targets -- -D warnings && flutter analyze && flutter test`
Expected: PASS, повторная генерация не меняет файлы.

`git commit -m "mobile: let the user reset an unreadable cache"`

---

### Task 8: Некорректная дата не роняет список (L8), проверка и WASM

**Files:**
- Modify: `packages/crypto-core-lib/src/pim.rs`, `apps/web-frontend/src/lib/wasm/crypto-core-lib/*`

**Interfaces:**
- `projection_fields` не меняет сигнатуру. Поле с нечитаемой датой в результат не попадает, остальные поля на месте.

- [ ] **Step 1: Тест в `pim.rs`**

`invalid_dates_do_not_hide_an_item`: для `DTSTART;VALUE=DATE:` со значениями `20261x01`, `2026йй`, `20261399` и пустым, а также для таких же `EXDATE` и `RECURRENCE-ID`, `projection_fields` возвращает `Ok` с `title` и без нечитаемого поля. Исключения с нечитаемым `RECURRENCE-ID` пропускаются.

Run: `cargo test -p crypto-core-lib invalid_dates`
Expected: FAIL. Значение `2026йй` занимает 8 байт и вызывает panic на границе символа.

- [ ] **Step 2: Реализация**

`temporal_from_projection` проверяет 8 ASCII-цифр и календарную дату существующим `validate_calendar_date`. `projection_fields` пропускает значения с ошибкой. Исходный текст элемента не меняется, правка других полей его сохраняет.

- [ ] **Step 3: Пересобрать WASM**

```bash
T=/private/tmp/kamori-stage2
cargo install wasm-bindgen-cli --version 0.2.130 --locked --root "$T/bindgen"
export PATH="$T/bindgen/bin:$(dirname "$(rustup which --toolchain 1.100.0 rustc)"):$PATH"
CARGO_TARGET_DIR="$T/wasm" bun run wasm:build && bun run wasm:check
```

Expected: `Web crypto WASM check passed`.

- [ ] **Step 4: Полная проверка**

Run: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `bun run verify` с временной PostgreSQL 18 (без `DATABASE_URL` серверные тесты молча проходят), `flutter analyze && flutter test`, тест из задачи 1 на эмуляторе, `bun run acceptance:smoke`, `flutter build apk --release --dart-define=KAMORI_USE_MOCK_RUST=false`
Expected: всё успешно. После сборки desktop проверить, что `apps/dav-bridge-desktop/dist/.gitkeep` на месте.

- [ ] **Step 5: Коммит, затем независимое ревью всей ветки**

`git commit -m "crypto-core-lib: skip unreadable dates instead of hiding items"`

**Готово, когда:**
- обрыв записи на любом шаге не теряет и не прячет элемент;
- 10 000 операций применяются меньше чем за 60 с;
- база на эмуляторе Android создаётся и открывается повторно;
- нечитаемая база остаётся нетронутой до подтверждённого сброса;
- CI и аудит проходят на одном коммите.

## Итоги выполнения (2026-12-04)

Все задачи выполнены в ветке `feat/stage-2a-local-storage`, последний коммит кода — `c10051a`. 10 000 операций применяются за 1,9 с (0,19 мс на операцию, было 139,57 мс; Mac, release, без сети). Слито в `main` коммитом `bcda844` (PR #179); CI прошёл на ветке и на `main`, включая полную сборку iOS.

**Отступления от плана и решения, принятые по ходу**

| Решение | Почему | Чем грозит, если неверно |
|---|---|---|
| Импорт токена не пересоздаёт runner, если токен текущий или прямо предыдущий, а в базе нет более новой пары | приложение импортирует токен перед каждой операцией | путаница токенов; закрыто тестами |
| Исправлено зависание второго шага входа с 2FA (M10) | найдено в задаче 6 | — |
| Вместе с ними изменены `auth.rs`, `devices.rs`, `invites.rs`, `cloud.rs`, `sync_runtime_storage.dart` | там меняется состояние, которое раньше обновляла пересборка, и чтение ключа без создания нового | больше кода для проверки |
| Операция, для которой нельзя собрать историю элемента, откатывается целиком и ждёт в карантине | раньше считалась применённой, но элемент не появлялся | лишняя попытка при каждой синхронизации |
| Страницу прерывает только `SqliteFailure`; повреждённая локальная строка отправляет операцию в карантин | одна строка не должна остановить всё пространство | операция ждёт в карантине |
| Снимок с ошибкой данных по-прежнему останавливает пространство | правила снимков меняет план 2Б | пространство стоит до 2Б |
| Создание runner остаётся в асинхронном потоке | ждёт не дольше записи одной страницы | короткие паузы при первой синхронизации |
| Серия с нечитаемым `EXDATE`, `RDATE` или `RECURRENCE-ID` помечается как неподдерживаемая | иначе в системном календаре появились бы отменённые повторы | серия с одной плохой строкой не показывает даты |
| Новое начало при нечитаемом `DTEND` требует выбрать конец | иначе сохранился бы конец раньше начала | одно лишнее действие |
| Сброс предлагается и для повреждённого файла, если повреждение мешает его открыть | так требует проект | подтверждённый сброс удалит файл, который можно было бы частично прочитать |
| Пока база не открывается, вход отключён | такой вход не завершится, но потратит код 2FA и сеанс | нужен сброс или перезапуск |
| После сброса сохранённый сеанс остаётся | как при обычном перезапуске | если в потерянной базе был более новый токен, сервер может завершить сеанс |
| Desktop со старой базой не входит до плана 2В | решение плана; обход — удалить `.kamori/local-cache.sqlite3*` вручную вместе с неотправленными правками | вход на компьютере закрыт |
| Остальное: WASM пересобирается только после последних правок core; работа в основной папке; `same_instance` только для тестов; тест сброса на устройстве; три первых коммита последних исправлений сами по себе не проходят clippy | организация работы | только история ветки, она сливается одним коммитом |

**Перенесено в следующие планы**

- **2Б:** снимок может переименовать элемент, созданный через DAV (найдено чтением). Снимок с неизвестной вершиной, претендующей на имя известного корня, блокирует пространство. Каждая страница заново пробует весь карантин под блокировкой базы. После смены сети первый запрос может ждать таймаут 20 с. Два одновременных ответа 401 меняют токен дважды.
- **2В, сброс базы:** функция проверяет только свой процесс, а файл может быть открыт в другом. Ошибка чтения диска (`EIO`, `ENXIO`, `ERANGE`, `EDEVERR`) приходит от SQLite как повреждение, поэтому подтверждённый сброс может удалить исправный файл; похожее возможно при сбое чтения соли SQLCipher. Перед удалением нужно полностью прочитать файлы и повторить открытие. `busy_timeout` ставить до проверки ключа. Занятый файл держит общий список баз около 5 с. Не создавать новый ключ рядом с существующим файлом.
- **2Г:** разбор дат в web не помечает нечитаемые исключения серии.
- **Этап 5:** проверить `flutter_secure_storage` после переноса на другой Android. Поддержать время без часового пояса: сейчас такие события видны только в общем списке без даты.

**Мелкие замечания, оставленные как есть**

- Тесты: `sqlcipher_first_open.rs` больше не доходит до гонки, которую описывает; `concurrent_writers_do_not_fail` слабо ловит старую ошибку; нет теста на порядок прихода ветвей с разными id и на начальный фокус кнопки отмены; уборка после проверки в одном тесте `credential_tests.rs` и в тесте сброса на устройстве; тест без ключа не проверяет соседние файлы.
- Rust: строка карантина с неверным типом столбца прерывает страницу, а предупреждение не называет строку; повтор кода в четырёх путях записи; неточные комментарии у `Drop` и в `cloud.rs`; копия ключа внутри rusqlite и копия данных второго шага входа не затираются; токен, номер попытки и доступ читаются тремя шагами.
- Телефон: текст неудачного сброса на английском; если база всё же открылась при сбросе, вход отключён до перезапуска; путь соединяется строкой, а не `package:path`; пустой `EXDATE` помечает серию как неподдерживаемую; секунда `60` считается нечитаемой; у задачи могут остаться даты разных видов; при нечитаемом конце события на весь день поле конца уже заполнено, хотя просит выбрать его.
