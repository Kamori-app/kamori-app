# Этап 2В. Desktop: план реализации

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** desktop открывает свой кэш при любом способе запуска, работает без сети из сохранённых данных, не выходит из аккаунта из-за временного сбоя, показывает состояние каждого пространства и застрявшие правки, а читатель не может изменить пространство через DAV.

**Architecture:** Кэш лежит в локальной папке данных приложения, ключ к нему хранится в keychain под постоянным именем, второй экземпляр приложения кэш не трогает. Runner создаётся при входе или при восстановлении из одного токена обновления и живёт до выхода; кнопка «Запустить мост» включает и выключает только DAV-сервер, и её состояние запоминается. «В аккаунте» значит «runner существует». Пространства с ключами и ролью запоминаются в зашифрованном кэше, и запуск без сети берёт их оттуда.

**Tech Stack:** Rust 1.100.0, Tauri 2.11, Svelte 5, rusqlite 0.43 (SQLCipher), reqwest, Playwright 1.65.

**Spec:** `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`, этап 2, раздел «Desktop»; дефекты L1, L3 (DAV), L7, L11 и переносы из плана 2Б («Итоги выполнения» и реестр, раздел «Переносы из плана 2Б»). Хранилище — [план 2А](2026-12-04-stage-2a-local-storage.md), синхронизация — [план 2Б](2026-12-04-stage-2b-sync.md). План проверен моделью Fable (3 критичных, 15 важных, 13 мелких замечаний); решения по ним — в «Итогах».

## Границы

| Входит | Не входит |
|---|---|
| Путь и ключ кэша desktop, один экземпляр, отложение нечитаемого кэша | Web — 2Г |
| Запуск без сети, вход и выход без зависаний | Перешифровка правок, ждущих новых ключей, — этап 4 |
| Экран состояний пространств и застрявших правок на desktop | Фильтры запросов DAV и версия коллекций (L9) — этап 5 |
| Роль читателя в DAV | Лимиты и расход — этап 3 |
| В Rust core: отправка только своих правок, сброс без ключа (его получает и телефон), runner из токена обновления | Автоматический повтор после сбоя (M1) — этап 5 |

Kamori до этапа 4 не используется, поэтому старые кэши, ключи и записи keychain не переносятся. Кэши, созданные до 2В, не поддерживаются: после обновления desktop входит заново с пустым кэшем.

## Global Constraints

- Действуют `AGENTS.md` и `SPEC.md`. Пути: `apps/kamori-desktop`, `apps/kamori-mobile`. Формат операций, снимков и ответов сервера не меняется; сервер не меняется.
- Относительный путь кэша остаётся `.kamori/local-cache.sqlite3`; на desktop он отсчитывается от `app_local_data_dir()` (идентификатор `app.kamori.desktop`).
- **Нечитаемый кэш.** `cache_unreadable` возникает только в двух случаях: keychain ответил `NoEntry`, а файл есть; или ключ есть, а открытие кончилось `CacheOpenError::Unreadable`. Любая другая ошибка keychain — `keychain_unavailable`: сброс не предлагается, ключ не создаётся, файл не трогается. Рядом с существующим файлом кэша новый ключ не создаётся никогда — ни на desktop, ни на телефоне.
- **Сброс не удаляет данные.** Сброс переименовывает файл кэша, `-wal` и `-shm` в `<имя>.unreadable-<unix ms>` (основной файл последним) и сохраняет ключ, если он был, под тем же суффиксом. Приложение эти файлы не удаляет.
- Все записи в кэш идут через `LocalCache::write`; во время записи нет сетевых запросов.
- Каждый запрос desktop к серверу имеет таймаут: соединение 5 с, запрос 20 с (`cloud_http_client()` из core).
- Из аккаунта выводит только законченный сеанс (`SessionEnded`: 401 с телом Kamori на запрос после обновления токена или на само обновление). `Offline`, `Unavailable`, `RateLimited`, таймаут и любой `Refused` сеанс сохраняют. Выход не трогает кэш и очередь.
- Пользователь не теряет данные: застрявшие правки удаляются только его явным действием, правки, ждущие ключей, удалить нельзя (решение владельца).
- Новый ключ устройства без сети не создаётся: нет сохранённой идентичности — нужно войти заново.
- Тексты интерфейса на русском и английском, причина словами, у неизвестного кода — общая фраза с кодом. Тексты лежат в словарях страниц (`ui/lib/i18n.ts` хранит только язык).
- Новый код начинается с падающего теста.
- Хостинг не трогать. Push, PR и слияние — только после «да» владельца.
- Коммиты заканчиваются строкой `Co-Authored-By:` с моделью, которая писала коммит.

Сокращения: `core` — `packages/crypto-core-lib/src`, `lbr` — `core/local_bridge_runner`, `desk` — `apps/kamori-desktop/src-tauri/src`, `ui` — `apps/kamori-desktop/src`, `mob` — `apps/kamori-mobile/lib/src`, `pw` — `tests/acceptance/specs/desktop-ui.spec.ts`.

## Review Focus

1. **Запуск без сети после прежнего входа.** Сеанс сохранён, главный экран показан с причиной «нет сети», DAV-мост снова слушает, отдаёт данные из кэша, правка через DAV встаёт в очередь и уходит, когда сеть вернётся. (Задачи 4, 7, 9)
2. **503 или таймаут на `GET /spaces`, на пакетах ключей или страница портала с кодом 200 при запуске.** Пользователь остаётся в аккаунте, пространства берутся из кэша, токен, полученный перед сбоем, сохранён в keychain. (Задача 9)
3. **Ключ в keychain недоступен или потерян, а файл кэша остался.** Недоступен — ничего не предлагается и не создаётся; потерян — сброс с подтверждением откладывает файл, после сброса вход работает; второй экземпляр сброс не делает. (Задачи 2, 5)
4. **Читатель сохраняет событие или контакт в Apple Calendar/Contacts.** 403, в очереди ничего; коллекция показана только для чтения; после возврата роли редактора запись проходит. (Задачи 3, 9)
5. **Выход во время входа: зависший запрос, ответ уже в пути, TOTP, неполный ответ.** Вход прекращается сразу, на сервере не остаётся сеанса, токены не возвращаются в память. (Задача 8)

---

### Task 1: Отправляются только свои правки

**Files:**
- Modify: `lbr/{outbox,sync,cache}.rs`, `core/frb_api/invites.rs`
- Test: `lbr/outbox.rs`, `lbr/sync_tests.rs`, тесты `core/frb_api/invites.rs`

**Interfaces:**
- Produces: `next_sendable(conn, space_id, author: Uuid)` и `due_retry(conn, space_id, reason, now_ms, author: Uuid)` выбирают только правки `author`; правка, корень цепочки которой принадлежит другому автору, не выбирается. `space_statuses` и `has_sendable_edit` считают только свои правки. Без идентичности устройства не выбирается ничего.

- [ ] **Step 1: Тесты**

- `next_sendable_skips_edits_of_another_author`, `due_retry_skips_edits_of_another_author`, `nothing_is_sendable_without_a_device_identity`.
- `sync_tests::shared_phone_does_not_send_the_other_accounts_edits`: две идентичности в одном кэше, у каждой правка в общем пространстве; проход второй отправляет только свою, сервер не получает чужую.
- `pending_counts_only_own_edits`; сохранение по-прежнему не декодирует очередь.
- `invite_guard_ignores_the_edits_of_another_account`.

Run: `cargo test -p crypto-core-lib --features frb -- author own_edits invite_guard`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Новая таблица `outbox_authors (space_id, client_op_id, author_device_id)` с `ON DELETE CASCADE`, как у `outbox_holds`; пишется в `queue_operation` той же транзакцией и следует за её `ON CONFLICT … DO UPDATE`. `oldest_edit` соединяет очередь с ней; конверты не декодируются. Правило 2Б «чужие правки остаются в очереди и уходят, когда автор войдёт снова» сохраняется. Охрана приглашения считает только свои правки: чужие правки этого пространства после смены ключа ждут новых ключей до этапа 4.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib`, `cargo test -p crypto-core-lib --features frb`
Expected: PASS.

`git commit -m "crypto-core-lib: send only the edits of the signed-in device"`

---

### Task 2: Сброс без ключа откладывает кэш, ключ не создаётся рядом с файлом

**Files:**
- Modify: `lbr/cache.rs`, `core/frb_api.rs`, `core/frb_api/bridge.rs`, сгенерированный FRB-код, `mob/rust/*.dart`, `mob/state/bridge_controller.dart`, `mob/services/sync_runtime_storage.dart`, `mob/services/background_sync_service.dart`
- Test: `lbr/cache.rs`, `core/frb_api/credential_tests.rs`, `apps/kamori-mobile/test/bridge_controller_test.dart`, тест фоновой синхронизации

**Interfaces:**
- Produces: `reset_unreadable_cache(path: &Path, key: Option<CacheKey>) -> Result<SetAside>`; `SetAside { suffix: String }` — суффикс `.unreadable-<unix ms>`, под которым отложены файлы. С ключом — откладывает только файл, который этим ключом не открывается. Без ключа — откладывает файл, который не открыт в этом процессе. Вызывающий передаёт `None` только после ответа хранилища «записи нет».

- [ ] **Step 1: Тесты**

- `reset_without_a_key_sets_the_cache_aside`: байты отложенного файла не изменились, по старому пути файла нет; `reset_without_a_key_refuses_an_open_cache`; `reset_with_a_key_refuses_a_readable_cache`.
- `reset_refuses_a_cache_that_cannot_be_read_from_disk`: тестовая точка внедрения в `open_cache` выдаёт ошибку ввода-вывода — ничего не тронуто, ошибка не `cache_unreadable`.
- `reset_opens_the_cache_twice_before_setting_it_aside`: вторая попытка удалась — файл остаётся.
- Dart: `missing key with a cache file creates no key` (контроллер сообщает `cache_unreadable`, ключ в хранилище не появился); `missing key resets the cache after confirmation` (сброс без ключа, затем новый ключ и пустой кэш); `background sync with a missing key does nothing`.

Run: `cargo test -p crypto-core-lib -- reset`; `cd apps/kamori-mobile && flutter test test/bridge_controller_test.dart`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Перед отложением файл и `-wal` читаются целиком, открытие с ключом повторяется второй раз; ошибка чтения отменяет сброс (перенос из 2А, `EIO`). На телефоне ключ создаётся только когда файла кэша нет; иначе — `cache_unreadable`, сброс без ключа. Если ключ был, телефон сохраняет его под суффиксом `SetAside`.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib --features frb`, `cd apps/kamori-mobile && flutter analyze && flutter test`
Expected: PASS.

`git commit -m "crypto-core-lib, mobile: set an unreadable cache aside and never create a key next to it"`

---

### Task 3: Пространства в кэше и роль читателя в DAV (L3)

**Files:**
- Modify: `lbr/{cache,mod,dav,types}.rs`
- Test: `lbr/dav_tests.rs` (создать, если тестов DAV в модуле нет), `packages/crypto-core-lib/tests/dav_conformance.rs`

**Interfaces:**
- Produces:
  - `SpaceRecord { space_id: Uuid, name: String, key_epoch: u32, cmk: [u8; 32], sync_start_seq: u64, read_only: bool }`, `ZeroizeOnDrop`.
  - `LocalBridgeRunner::remember_spaces(&self, spaces: Vec<SpaceRecord>) -> Result<()>`: заменяет сохранённый список текущего аккаунта (адрес сервера и аккаунт берутся из runner) и регистрирует ключи, как `register_collection_key_epoch_from`.
  - `LocalBridgeRunner::remember_space(&self, space: SpaceRecord) -> Result<()>`: добавляет одно пространство (новое созданное).
  - `LocalBridgeRunner::remembered_spaces(&self) -> Result<Vec<SpaceRecord>>`: только для текущего аккаунта.
  - `LocalBridgeRunner::forget_spaces(&self) -> Result<()>`: удаляет записи текущего аккаунта; выход вызывает её вместе с `clear_persisted_credentials`.
  - `LocalBridgeRunner::set_dav_enabled(&self, on: bool) -> Result<()>` и `dav_enabled(&self) -> Result<bool>`: запомненное состояние DAV-моста текущего аккаунта.

- [ ] **Step 1: Тесты**

- `remembered_spaces_survive_a_restart`; `remembered_spaces_of_another_account_are_not_returned`; `sign_out_leaves_no_space_key_in_the_cache`; `dav_enabled_survives_a_restart`.
- `reader_put_is_forbidden_and_queues_nothing`, `reader_delete_is_forbidden_and_queues_nothing` — для календаря и для контактов: 403, очередь пуста, проекция не изменилась.
- `editor_again_may_write`.
- `propfind_reports_read_only_privileges`: у коллекции читателя (календарь и контакты) `d:current-user-privilege-set` содержит только `d:read`, у остальных — `d:read`, `d:write`, `d:write-content`, `d:bind`, `d:unbind`.

Run: `cargo test -p crypto-core-lib -- reader remembered propfind dav_enabled sign_out`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Новая таблица кэша для записей пространств, с адресом сервера и аккаунтом; ключ пространства защищён шифрованием всего кэша. Проверка роли — в `put_resource` и `delete_resource` до записи в очередь (путь DAV). Свои клиенты (`upsert_pim_item`, `delete_pim_item`) проверку не получают: роль там проверяют интерфейсы телефона и web.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib`, `cargo test -p crypto-core-lib --features frb`
Expected: PASS, включая `dav_conformance`.

`git commit -m "crypto-core-lib: remember spaces with their role and refuse reader writes in DAV"`

---

### Task 4: API runner для desktop

**Files:**
- Modify: `lbr/{mod,types,cloud,outbox,dav}.rs`, `web-crypto-wasm` манифест (`bun run wasm:build`)
- Test: тесты модулей `lbr`

**Interfaces:**
- Produces:
  - `LocalBridgeConfig.access_token` может быть пустым, если есть токен обновления (свой или в кэше): `LocalBridgeRunner::new` больше не отказывает; первый запрос получает 401 и обновляет токен (`lbr/cloud.rs`, путь уже есть).
  - `LocalBridgeRunner::set_dav_credentials(&self, username: String, password: String)`: слушатель сразу принимает только новый пароль.
  - `pub fn cloud_http_client() -> Result<reqwest::Client>`: готовый клиент с таймаутами 5 с и 20 с, экспортирован из `lbr`.
  - `pub fn code(&self) -> &str` у `SyncStopReason`, `HoldState` и `CloudError` (код сервера или `offline`, `unavailable`, `rate_limited`, `session_ended`).

- [ ] **Step 1: Тесты**

- `runner_without_an_access_token_refreshes_on_the_first_request`; `runner_without_an_access_token_serves_dav_offline`; `runner_without_any_token_is_refused`.
- `rotated_dav_password_is_the_only_one_the_listener_accepts`.
- `codes_are_stable`: по одному значению каждого варианта трёх типов.

Run: `cargo test -p crypto-core-lib -- without_an_access_token without_any_token rotated_dav codes_are_stable`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.

- [ ] **Step 3: Проверить и сделать коммит**

Это последняя задача, которая меняет core: здесь же пересобрать WASM.

Run: `cargo test -p crypto-core-lib`, `cargo test -p crypto-core-lib --features frb`, `cargo clippy -p crypto-core-lib --no-default-features --features frb --all-targets -- -D warnings`, `PATH=<wasm-bindgen 0.2.130>/bin:$PATH bun run wasm:build && bun run wasm:check`
Expected: PASS.

`git commit -m "crypto-core-lib: build a runner from a refresh token and expose desktop helpers"`

---

### Task 5: Путь и ключ кэша, один экземпляр, сброс на desktop (L1)

**Files:**
- Modify: `desk/{lib,state,models}.rs`, `desk/commands/{common,window,auth,bridge,session}.rs`, `apps/kamori-desktop/src-tauri/permissions/default.toml`, `apps/kamori-desktop/src-tauri/Cargo.toml`, `ui/App.svelte`, `ui/lib/pages/LoginPage.svelte`, `ui/lib/tauri.ts`, `pw` и его мок IPC, `AGENTS.md`
- Test: тесты модулей `desk`, `pw`

**Interfaces:**
- Consumes: `reset_unreadable_cache` (задача 2), `code()` (задача 4).
- Produces:
  - `UiError { code: String, message: String }` (Serialize) и обёртка вызова в `ui/lib/tauri.ts`, которая превращает отказ IPC в типизированную ошибку; все страницы показывают ошибку через неё. Задачи 6–10 используют только её.
  - Команда `reset_local_cache() -> Result<SetAsideView, UiError>`: сама читает keychain; ключ есть — передаёт его, так что читаемый кэш не откладывается; `None` — только после `NoEntry`; отказывает, пока runner существует.
  - `restore_session` и вход возвращают `cache_unreadable` или `keychain_unavailable` по правилу Global Constraints; кэш открывается до первого запроса к серверу, поэтому ошибка кэша не оставляет сеанса на сервере.
  - `DesktopState` создаётся в `.setup()`; путь кэша и имя учётной записи keychain — его поля: в `run()` это `app_local_data_dir()/.kamori/local-cache.sqlite3` и `local-cache-key`, в тестах — свои значения на каждый тест. `set_backend` путь не меняет.
  - Блокировка: файл `.kamori/desktop.lock` рядом с кэшем, исключительная блокировка (`std::fs::File::try_lock`) на всё время процесса; без неё кэш не открывается и сброс не выполняется. Второй экземпляр показывает «Kamori уже открыт» и ничего не делает с кэшем.

- [ ] **Step 1: Тесты**

- `every_registered_command_is_allowed`: имена из `generate_handler!` в `desk/lib.rs` совпадают со списком `permissions/default.toml` (сейчас там нет `restore_session` и `open_license`, поэтому восстановление сеанса после перезапуска отклоняется и UI молча уходит на вход).
- `cache_path_is_inside_the_local_app_data_folder`: путь абсолютный, кончается на `.kamori/local-cache.sqlite3`; смена адреса сервера путь не меняет.
- `existing_cache_without_a_key_is_unreadable_and_no_key_is_created`; `keychain_failure_with_a_cache_offers_no_reset_and_creates_no_key`; `malformed_key_offers_no_reset`.
- `reset_with_a_key_present_refuses_a_readable_cache`; `reset_is_refused_while_signed_in`; `second_instance_cannot_reset_the_cache`; `reset_sets_the_cache_aside_and_a_new_sign_in_works`.
- `cache_error_at_sign_in_leaves_no_server_session`: при `cache_unreadable` сервер не получил ни одного запроса входа.
- Playwright (мок IPC отклоняет простым объектом `{code, message}`, как настоящий IPC): при `cache_unreadable` запуск показывает объяснение и кнопку сброса; подтверждение говорит, что старые данные сохранены в папке приложения, действие по умолчанию — «Отмена»; при `keychain_unavailable` кнопки сброса нет; ошибка запуска больше не проглатывается переходом на вход без текста.

Run: `cargo test -p kamori-desktop -- cache reset keychain registered`; `bun run --filter kamori-desktop test`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces. Добавить в `permissions/default.toml` `restore_session`, `open_license`, `reset_local_cache`. «Требуется TOTP» получает свой код `totp_required`. `AGENTS.md`: базовая папка кэша desktop — `app_local_data_dir()`.

- [ ] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p kamori-desktop`, `cargo clippy -p kamori-desktop --all-targets -- -D warnings`, `bun run --filter kamori-desktop test`
Expected: PASS.

`git commit -m "desktop: keep the cache in the app data folder, run once and offer a safe reset"`

---

### Task 6: Один клиент с таймаутами и обновление токена при создании пространства (L11)

**Files:**
- Modify: `desk/state.rs`, `desk/commands/{auth,collections,common}.rs`, `apps/kamori-desktop/src-tauri/clippy.toml` (создать)
- Test: тесты модулей `desk`

**Interfaces:**
- Consumes: `cloud_http_client()` (задача 4), `UiError` (задача 5).
- Produces: `DesktopState::http(&self) -> &reqwest::Client` — один клиент для всех запросов вне runner. Все ошибки `commands/auth.rs` и `collections.rs` доходят до границы команды как `UiError` с кодом.

- [ ] **Step 1: Тесты**

- `every_request_has_a_timeout`: сервер принимает соединение и молчит; вход по паролю, опрос входа через браузер, создание пространства кончаются кодом `unavailable` (в тесте — уменьшенный таймаут).
- `creating_a_space_refreshes_an_expired_token`.
- `clippy.toml` запрещает `reqwest::Client::new` и `reqwest::Client::builder` в крейте desktop (`disallowed-methods`); clippy проходит.

Run: `cargo test -p kamori-desktop -- timeout refreshes_an_expired`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces; все десять мест с `reqwest::Client::new()` переходят на `state.http()`.

- [ ] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "desktop: send every request through one client with timeouts"`

---

### Task 7: Runner на весь сеанс

**Files:**
- Modify: `desk/{state,models}.rs`, `desk/commands/{auth,bridge,collections,window,session}.rs`, `ui/App.svelte`, `ui/lib/stores/app.ts`, `ui/lib/tauri.ts`, `ui/lib/pages/DashboardPage.svelte`, `pw`
- Test: тесты модулей `desk`, `pw`

**Interfaces:**
- Consumes: `remember_space`, `forget_spaces`, `set_dav_enabled`, `dav_enabled` (задача 3), `set_dav_credentials` (задача 4).
- Produces:
  - Runner создаётся при входе и восстановлении и останавливается при выходе. Фоновая синхронизация идёт, пока runner существует. `start_local_server`/`stop_local_server` включают и выключают только слушатель DAV и запоминают это через `set_dav_enabled`; восстановление снова запускает слушатель, если он был включён.
  - «В аккаунте» значит «runner существует»: `DashboardSnapshot.signed_in` заменяет `has_access_token`; `require_access_token()` в `bridge.rs`, `collections.rs`, `window.rs` заменяется проверкой runner.
  - `rotate_dav_credentials` вызывает `set_dav_credentials`.
  - `create_collection` вызывает `remember_space`.

- [ ] **Step 1: Тесты**

- `sync_runs_without_the_dav_server`: после входа правка через runner уходит, хотя слушатель не запущен; `sync_now` работает при выключенном мосте.
- `restore_starts_the_listener_that_was_on`; `stopped_listener_stays_stopped_after_restore`.
- `rotated_dav_password_reaches_the_running_listener`.
- `created_space_is_remembered`.
- `sign_out_forgets_spaces_and_keeps_the_queue`.
- Playwright: «Синхронизировать» доступна при остановленном мосте (меняется прежнее ожидание в `pw`).

Run: `cargo test -p kamori-desktop -- without_the_dav listener rotated_dav created_space sign_out`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.

- [ ] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "desktop: keep one runner for the whole session and remember the bridge state"`

---

### Task 8: Выход прерывает любой вход

**Files:**
- Modify: `desk/state.rs`, `desk/commands/{auth,session}.rs`
- Test: тесты модулей `desk`

**Interfaces:**
- Produces: три запроса, которые выдают токены (`/auth/signin/finish`, `/auth/signin/totp`, `/auth/device-authorization/token`), выполняются в своей задаче. Выход сразу возвращает управление вызову входа, а задача дожидается ответа или таймаута и, если её никто не ждёт, отзывает полученный сеанс. Токен обновления попадает в память только вместе с токеном доступа.

- [ ] **Step 1: Тесты**

- `signout_ends_a_password_signin_that_hangs`; `signout_ends_a_browser_login_poll_that_hangs`.
- `signin_given_up_after_the_server_answered_revokes_the_session`: сервер задерживает тело ответа `/auth/signin/finish`, пользователь выходит, сервер затем получает `/auth/logout` с этим токеном; то же для `/auth/signin/totp` и опроса входа через браузер.
- `incomplete_browser_login_answer_revokes_the_session`, `incomplete_password_login_answer_revokes_the_session`: нет токена обновления, нет `device_enrollment_token`, нет `username` или мастер-ключ не раскрывается — сервер получает `/auth/logout`.

Run: `cargo test -p kamori-desktop -- signout_ends given_up incomplete_`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.

- [ ] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "desktop: let sign-out end any sign-in and revoke what it issued"`

---

### Task 9: Запуск без сети и временные сбои (L7)

**Files:**
- Modify: `desk/commands/{auth,bridge,common,session}.rs`, `desk/state.rs`, `ui/lib/pages/DashboardPage.svelte`, `pw`
- Test: тесты модулей `desk`, `pw`

**Interfaces:**
- Consumes: `remember_spaces`, `remembered_spaces` (задача 3), runner из токена обновления (задача 4), runner на весь сеанс (задача 7).
- Produces: восстановление сначала поднимает runner из keychain (идентичность устройства и учётные данные DAV читаются функциями «только загрузить») и сохранённых пространств, затем пробует обновить токен и список. Роль из `/spaces`: `read_only = role != "editor" && role != "owner"` — неизвестная роль даёт только чтение.

- [ ] **Step 1: Тесты** — через команды, не через вспомогательные функции.

- `startup_without_a_network_keeps_the_session_and_serves_the_cache`: после восстановления без сети `dashboard_snapshot` показывает сеанс, `start_local_server` проходит, `dav_connection_info` возвращает адреса, DAV `GET` отдаёт данные; правка встаёт в очередь и уходит, когда сервер появляется.
- `startup_without_a_device_identity_asks_to_sign_in` и новая идентичность не создана.
- `startup_503_on_spaces_keeps_the_session`: и токен, полученный перед 503, лежит в keychain; то же для 503 на `/spaces/recovery-key-packages`, на загрузке пакета ключей и для 200 со страницей портала. `startup_timeout_on_refresh_keeps_the_session`.
- `startup_401_on_refresh_signs_out_and_keeps_the_cache`; `revoked_device_is_signed_out_by_the_refused_refresh_and_keeps_its_cache`.
- `session_ended_in_a_cycle_signs_out_once_and_keeps_the_unsent_edits`: выход передаётся отдельной задаче, цикл не ждёт сам себя.
- `restore_does_not_wait_for_a_signin_that_is_still_provisioning`.
- `offline_cycle_stores_the_stop_reason`: без сети каждое известное пространство получает `Offline`, хотя обновление списка не удалось.
- `stopped_space_is_logged_once`: одна и та же причина в нескольких циклах даёт одно предупреждение; итог цикла пишется, только если что-то изменилось.
- `reader_role_from_the_server_makes_the_dav_collection_read_only`, `editor_role_returned_makes_it_writable_again`, `unknown_role_is_read_only` — через `reconcile_device_and_spaces`.
- `missing_space_holds_its_edits_and_a_listed_space_without_keys_does_not`: множество для `hold_edits_of_missing_spaces` — id из ответа сервера.
- Playwright: восстановление без сети показывает главный экран с причиной «нет сети».

Run: `cargo test -p kamori-desktop -- startup offline logged role session_ended missing_space restore_does_not`
Expected: FAIL.

- [ ] **Step 2: Реализация**

Неудача обновления, кроме `SessionEnded`, оставляет сеанс и повторяется в следующем цикле. Цикл выполняет `sync_spaces` и тогда, когда обновление списка не удалось. После каждого успешного обновления списка — `remember_spaces` и `hold_edits_of_missing_spaces`. Цикл, кончившийся `SessionEnded`, передаёт выход отдельной задаче и возвращается.

- [ ] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "desktop: start without a network and keep the session through temporary faults"`

---

### Task 10: Экран состояний на desktop

**Files:**
- Create: `ui/lib/pages/SpaceStatesPage.svelte`, `ui/lib/components/HeldEdits.svelte`
- Modify: `desk/commands/bridge.rs`, `desk/lib.rs` (`generate_handler!`), `permissions/default.toml`, `ui/lib/tauri.ts`, `ui/lib/stores/app.ts`, `ui/lib/pages/DashboardPage.svelte` (ссылка на экран и ошибка фоновой синхронизации), `pw` и его мок IPC
- Test: тесты модулей `desk`, `pw`

**Interfaces:**
- Consumes: `space_statuses`, `held_edits`, `release_blocked_edits`, `discard_blocked_edit` (2Б), `code()` (задача 4).
- Produces: команды `space_states() -> Vec<SpaceState>`, `held_edits() -> Vec<HeldEditView>`, `retry_space(space_id)` (снимает блокировку и сразу отправляет), `discard_edit(space_id, operation_id) -> u32`; `SpaceState` добавляет к `SpaceStatus` имя пространства, `read_only` и время последней удачной синхронизации.

**Что видит пользователь** — те же состояния и фразы, что на телефоне (таблица задачи 8 плана 2Б), плюс «Только чтение» у пространства читателя и время последней удачной синхронизации. Ошибка фоновой синхронизации видна на главном экране. Экран перечитывает состояния каждые 5 с, пока виден, и после каждого действия пользователя.

- [ ] **Step 1: Тесты**

- Rust: команды читают состояние без сети; `retry_space` отправляет снятую правку; `discard_edit` отказывает для ждущих ключей и для чужих правок.
- Playwright: каждое состояние на двух языках; «Повторить» и «Удалить правку» с подтверждением, где названо число зависимых правок, действие по умолчанию — «Отмена»; у ждущих ключей кнопок нет, есть пояснение; ошибка фоновой синхронизации показана; новое состояние появляется без действия пользователя (опрос).

Run: `cargo test -p kamori-desktop -- states retry_space discard_edit`; `bun run --filter kamori-desktop test`
Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces; четыре команды добавить в `permissions/default.toml`. Снимки экрана на русском и английском приложить к отчёту задачи.

- [ ] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "desktop: show the state of every space and the edits that are stuck"`

---

### Task 11: Документы и полная проверка

**Files:**
- Modify: `SPEC.md` (§6 «Offline state and conflicts» и §8 «Desktop DAV bridge»: кэш, один экземпляр, запуск без сети, роль читателя), `AGENTS.md`, `apps/kamori-desktop/README.md`, `docs/whitepapers/desktop-dav-bridge{,.ru}.md`, реестр в `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`, этот план («Итоги выполнения»)

- [ ] **Step 1: Документы**

У L1, L3, L7, L11, переносов 2Б и найденного дефекта «восстановление сеанса отклонялось списком разрешённых команд» в реестре указать, что сделано. В реестр на этап 5: отозванное устройство desktop не может войти снова, потому что `load_or_create_device_secrets` берёт отозванную идентичность, а `POST /devices` отвечает 409. Whitepaper desktop: где лежит кэш, что происходит без сети, с ролью читателя и при сбросе.

- [ ] **Step 2: Полная проверка**

Run: `cargo fmt --all -- --check`; clippy для workspace и для `crypto-core-lib --no-default-features --features frb`; `bun run verify` с PostgreSQL 18; `bun run wasm:check`; `flutter analyze && flutter test`; `bun run acceptance:smoke`; сборка `bun run --filter kamori-desktop tauri:build` без публикации; ручной запуск собранного приложения из Finder: вход, перезапуск, запуск без сети, второй экземпляр.
Expected: PASS, рабочая копия чистая.

- [ ] **Step 3: Коммит, затем независимое ревью всей ветки**

`git commit -m "docs: describe the desktop cache, offline start and reader role"`

**Готово, когда:**
- приложение, запущенное из Finder, входит, открывает свой кэш и восстанавливает сеанс после перезапуска;
- без сети после прежнего входа мост снова слушает, правки уходят, когда сеть вернётся;
- временный сбой сервера при запуске не выводит из аккаунта;
- потерянный ключ не приводит к новому ключу рядом со старым файлом, сброс требует подтверждения и откладывает файл, а недоступный keychain сброса не предлагает;
- второй экземпляр не трогает кэш;
- читатель не может изменить пространство через DAV, клиент DAV видит его только для чтения;
- выход прерывает любой вход, на сервере не остаётся сеанса;
- desktop показывает состояние каждого пространства и позволяет повторить или удалить заблокированную правку;
- на общем телефоне один аккаунт не отправляет правки другого;
- CI и аудит проходят на одном коммите.

## Итоги выполнения

Решения, принятые при проверке плана (Fable):

| Решение | Почему | Цена, если неверно |
|---|---|---|
| Сброс откладывает файлы под суффиксом `.unreadable-<ms>`, а не удаляет | Правило владельца «пользователь не теряет данные» | Место на диске; удалить отложенное вручную |
| Неизвестная роль из `/spaces` — только чтение | Безопасная сторона | Новая роль не сможет писать через DAV, пока её не добавят |
| Состояние DAV-моста запоминается, слушатель стартует после перезапуска | Apple Calendar иначе получает отказ соединения после перезагрузки | Слушатель на localhost работает, когда его не ждут |
| Охрана приглашения считает только свои правки | Иначе на общем телефоне владелец не может пригласить, пока лежат чужие правки | Чужие правки ждут ключей до этапа 4 |
| Экран состояний опрашивает раз в 5 с | Без изменений в core и без событий Tauri | Задержка до 5 с, лишние вызовы IPC |
| Один экземпляр — через файл блокировки, без плагина | Проверяется тестом, без новой зависимости | Второй экземпляр показывает сообщение вместо перехода в первое окно |
| `device_revoked` не выводит из аккаунта | Сервер шлёт его только на правку; отзыв устройства и так даёт 401 на обновлении | — |
| Записи очереди до 2В не получают автора | Кэши до 2В не поддерживаются (никто не пользуется до этапа 4) | Старый кэш со строками в очереди надо сбросить |
| Свои клиенты (`upsert_pim_item`) роль в core не проверяют | Роль проверяют интерфейсы телефона и web; задача — DAV | Ошибка интерфейса даст отказ сервера `forbidden`, правка встанет в заблокированные |

Решения, принятые по ходу выполнения:

| Решение | Почему | Цена, если неверно |
|---|---|---|
| Исполнитель показывает RED для каждого названного теста, а не только для фильтра `Run:` | Фильтр пропускал два имени из задачи 1 | Нет |
| Промежуточные коммиты задач 1-3 оставляют манифест WASM устаревшим | Ветка сливается одним коммитом (squash), задача 4 пересобирает WASM | `wasm:check` красный только на этих промежуточных коммитах |
| Задача 2: замечания ревью «ключ проверяется до пароля не покрыт тестом» и «`cacheFileExists` при ошибке stat даёт false и не смотрит `-wal`» повышены до важных | Они нарушают ограничения: «новый код начинается с падающего теста» и «рядом с существующим кэшем новый ключ не создаётся никогда» | Один тест и более строгая проверка существования файла |
| Задача 2: хранилище языка и системной проекции тоже получили `resetOnError: false` | Тот же дефект, что и у ключа кэша (плагин мог стереть всё защищённое хранилище, включая ключ кэша); правило «не терять данные»; правка в одну строку на хранилище | Ещё один небольшой круг правок |
| Задача 3: тесты роли читателя написаны после кода, RED показан отключением проверки роли (204 вместо 403) | Проверка и схема простые, отключение доказывает, что тесты замечают удаление | Тесты могут пропустить случай, который TDD заметил бы; покрытие проверил ревьюер |
| Задача 5: замечание «тест с `PermissionsExt` без `#[cfg(unix)]`, падает под root» повышено до важного | Windows — целевая платформа релиза, модуль тестов desktop там не собирался бы | Один атрибут и защита от root |
| Задача 6: замечание «токены в памяти обновляются после записи в keychain, поэтому выход отзывает устаревший T0, а T1 остаётся на сервере» повышено до важного | Нарушает «на сервере не остаётся сеанса», та же функция, что и у I1 | Одна перестановка и тест |
| Задача 8: ответ входа с токеном доступа, но без токена обновления, отозвать нельзя (серверный `/auth/logout` требует токен обновления; сервер в 2В не меняется); тест проверяет, что ничего не сохранено и выход не отправлен | Другого пути отзыва без изменения сервера нет | Такой сеанс живёт на сервере до истечения токена доступа; записано в реестр для этапа 3 |
| Задача 8: фоновый отзыв сеанса, выданного после отказа пользователя от входа, теряется, если приложение закрыли раньше | Принято для 2В, чинить нужно на уровне сервера или очереди отзывов | Сеанс живёт до истечения срока; записано в реестр для этапа 3/5 |
| Задача 9: выход или новый вход во время фонового обновления при восстановлении может ждать до 5 с (срок защиты ротации) | Ожидание ограничено, как у обычных обновлений, и защищает ротированный токен | Задержка до 5 с; сказать владельцу |
| Задача 10: дефект Tailwind v4 исправляется отдельной небольшой задачей 10a до задачи 11 | Это дефект desktop в границах этапа, и от пригодного интерфейса зависят все ручные проверки | Ещё одна небольшая задача и ревью |
| Задача 10a: проверки раскладки при 1100 и 800 px вместо 1280 | Наложение появляется только в более узких раскладках | Нет |
| Задача 11: интерактивные проверки (вход, перезапуск, запуск без сети, Apple Calendar с ролью читателя из Finder) агент выполнить не может; он запускает собранный бинарник и проверяет старт, файл блокировки и второй экземпляр, остальное — список владельцу | Нет интерактивного доступа к Finder, keychain и календарю | Эти пути проверены только автоматическими тестами, пока владелец не пройдёт список |
| Итоговое ревью: в одну волну исправлений взяты ещё три пункта — (E) защита записей памяти и строк кэша от runner, которого выход уже снял (шире отложенного пункта задачи 7), (F) законченный сеанс в цикле синхронизации важнее локального сбоя обновления списка, (G) кнопка «Остановить вход» на странице входа | Без E выход может вернуть ключи пространств и имя пользователя; без F выход не передаётся, и сеанс остаётся; без G пятый пункт Review Focus (выход во время входа) недостижим из окна | Волна больше, один повторный круг ревью |
| Итоговое ревью: могут подождать устаревший `record_cycle` (задача 9), `take()` в опросе браузера, забирающий более новый вход (задача 8), позднюю очистку `pending_*` (задача 8), отдельную сборку vite на каждый тест раскладки (задача 10a), `read_everything` (задача 2), ответ портала с кодом 200 (задача 6, путь удалён), несовпадение суффикса при повторном откладывании на телефоне, перезапись главного ключа в каждом цикле, отсутствие передачи выхода из `create_space` при `session_ended` (это делает следующий цикл), ошибки остановленного runner под кодом `unknown` | Ни один пункт не теряет данные и не оставляет сеанс; итоговое ревью сочло их некритичными для закрытия этапа | Остаются известными мелочами до следующих этапов |
| После волны исправлений: строка в `AGENTS.md` (H1) не нужна | Строка о папке кэша desktop и файле блокировки там уже была | Нет |
| После волны исправлений: удаление правки на телефоне идёт без проверки цепочки (передаёт `None`) | На телефоне правки пишут только действия пользователя, пока открыт его диалог, ничего не добавляется | Когда на этапе 3 появятся фоновые записи системной проекции, телефон сможет удалить невиденную правку; записано в реестр (D9) |
| После волны исправлений: выход очищает keychain до отзыва, а строки ключей пространств в кэше забывает после отзыва (отменено после ревью Fable: S1 забывает строки и учётные данные кэша до отзыва, `0185f1d`) | Сеанс без токена в keychain не восстанавливается; строки привязаны к аккаунту | Если закрыть приложение во время отзыва, зашифрованные строки ключей остаются в кэше до следующего входа или выхода |
| Ревью Fable: вторая волна исправлений берёт I1 (остановка DAV-слушателя без ограничения времени), исправление фразы «из аккаунта выводит только законченный сеанс» в документах, порядок выхода (строки пространств забываются до отзыва) и дешёвые мелочи из отчёта Fable (текст подтверждения сброса без ключа, устаревший `record_cycle`, кнопки входа во время остановки, запреты в `clippy.toml`) | Владелец попросил ревью Fable, поэтому его замечания исполняются; ревью согласилось со всеми решениями, кроме порядка выхода | Ещё одна волна и повторное ревью |
| Ревью Fable, M1: подтверждение сброса получило одну фразу, верную в обоих случаях («ключ — тоже, если он ещё есть в связке ключей»), а не отдельный код ошибки для потерянного ключа | Окно получает `cache_unreadable` в обоих случаях и не выбирает текст по `message`; новый код затронул бы `blockingCodes`, условия кнопки и ошибки сброса, словарь панели, тесты Rust и формулировку глобального ограничения | Пользователь не узнаёт из окна, был ли ключ |
| Ревью Fable, M4: в `clippy.toml` добавлен только `reqwest::get` | `Client::default` и `ClientBuilder::default` приходят из `impl Default`; clippy отвечает на такой путь «does not refer to a reachable function», а запрет `Default::default` запретил бы его везде | Клиент без таймаутов через `Default` проверкой не ловится; остаётся ревью |
| Ревью Fable, M2: сброс `SyncStatus` при начале сеанса уже был (`begin_session_runner`, `bridge.rs:204`), добавлена только проверка живого runner | Не дублировать сброс | Нет |
| Волна Fable: отдельный коммит чинит сборку телефона (`--no-default-features --features frb`), сломанную исправлением E | `may_remember_spaces` называл `Connection` через импорт только для `local-bridge`; прошлая волна проверяла clippy с функциями по умолчанию | Нет |

### Задача 10a (добавлена в ходе выполнения)

Исправлена загрузка Tailwind v4 в desktop: `app.css` использовал директивы v3 (`@tailwind base/components/utilities`) с плагином v4 PostCSS, поэтому страницы почти не имели стилей. После исправления настройки кнопка настроек больше не налезает на заголовок; проверки раскладки собирают CSS во временную папку и не трогают отслеживаемый `dist`. Коммиты `0b46fe8`, `9234a57`.

### Исправления после итогового ревью

- **A** (`fad9697`). Удаление застрявшей правки передаёт число зависимых правок, которое видел пользователь; core в той же транзакции отказывает с `edit_changed`, если цепочка изменилась, окно перечитывает правку и спрашивает снова. Телефон сохраняет прежнюю сигнатуру: пока открыт его диалог, правки не добавляются.
- **B** (`b26c2bf`). Потерянный главный ключ аккаунта (`NoEntry`) больше не `keychain_unavailable`: при запуске сеанс завершается как без идентичности устройства, в цикле и при создании пространства — `session_ended`, и цикл передаёт выход.
- **C** (`b6a0d58`). `create_space` только читает идентичность устройства и без неё отказывает (`keychain_unavailable`) до запроса, новая идентичность не создаётся.
- **D** (`9a6c1fe`). Выход удаляет токен обновления и имя пользователя из keychain до запроса отзыва на сервер; закрытие приложения во время отзыва не возвращает сеанс.
- **E** (`4b2e7af`). Обновление и создание пространств, закончившиеся после выхода, ничего не сохраняют: память и имя в keychain пишутся только под `state.bridge`, пока их runner живой; core отказывает `remember_space(s)` остановленному runner и кэшу без аккаунта.
- **F** (`1471c66`). Цикл синхронизации отдаёт `session_ended` прежде локального сбоя обновления списка, и выход передаётся.
- **G** (`64ecb2e`). На странице входа кнопка «Остановить вход» («Stop signing in») видна во время входа паролем, ожидания второго фактора и опроса браузера; она вызывает `logout`, страница возвращается в исходное состояние и сообщает, что вход прерван.

### Исправления после ревью Fable

- **Сборка телефона** (`aaac939`). `may_remember_spaces` называет `rusqlite::Connection` полностью: сборка без `local-bridge` снова компилируется.
- **I1** (`3d24a22`). Остановка DAV-слушателя ждёт начатые запросы не дольше `DAV_STOP_GRACE` (3 с), затем закрывает их соединения; запись DAV, дошедшая до кэша после `stop_sending`, получает отказ (503) в своей транзакции и в очередь не попадает.
- **S1** (`0185f1d`). Выход забывает пространства с ключами и учётные данные в кэше до запроса отзыва, сразу после очистки keychain.
- **M1** (`3933dea`). Подтверждение сброса обещает сохранить ключ, только если он ещё есть в связке ключей (RU и EN).
- **M2** (`3b167fc`). Цикл синхронизации записывает счётчики, остановки пространств и итог только под `state.bridge`, пока его runner живой; цикл снятого runner не сообщает «сеанс завершён» новому сеансу.
- **M3** (`cb7ded1`). Кнопки «Войти» и «Продолжить в браузере» отключены, пока идёт остановка входа.
- **M4** (`d6e2f18`). `clippy.toml` запрещает `reqwest::get`.
- **D1–D3** (коммит документации этой волны). `SPEC.md`, README desktop и оба whitepaper точно говорят, когда приложение выводит из аккаунта (законченный сеанс или пропажа в keychain идентичности устройства, ключа аккаунта или учётных данных DAV) и что выход оставляет (зашифрованный кэш с ключом в keychain и очередь); whitepaper больше не говорит, что остановка bridge останавливает синхронизацию.

### Отложенные мелочи

Замечания ревью, которые не мешают закрыть этап и не исправлялись.

- **Задача 1.** Длинная строка в комментарии `oldest_edit`; `held_edits`, `hold_unlisted` и `queued_author` читают конверты ради автора, можно брать из `outbox_authors`.
- **Задача 2.** `read_everything` читает файл целиком (всплеск памяти на большом кэше телефона), нужен `io::copy` в пустоту; устаревший комментарий в `rust_bridge_api.dart:254`; два теста сброса частично повторяют друг друга; тест-охрана находит только вызовы поля `_storage`; новый импорт стоит выше импортов `dart:` в четырёх файлах; нет теста на запасное поведение при ошибке чтения языка; `integration_test/cache_path_test.dart` обновлён, но не запускался на устройстве.
- **Задача 3.** `remember_space(s)` без строки области сохраняет ключи под аккаунтом `""`, который не удаляет ни один выход (исправлено после итогового ревью, E); проверка роли читается вне транзакции записи (гонка с понижающей сверкой); тест списка не проверяет, какой именно href только для чтения; случаи читателя для обновления и удаления календаря только на VTODO; `remember_spaces` не выгружает ключи исчезнувших пространств; `clear_runtime_credentials` удаляет по аккаунту, а не по серверу; лишняя копия ключей в `spaces.to_vec()`.
- **Задача 4.** Два имени (`code`/`as_str`) у `SyncStopReason` и `HoldState`; `frb_api/devices.rs:168-176` берёт пустой токен доступа, если runner телефона когда-либо соберут без него; `code()` у `Refused` приходит с сервера, интерфейс обязан считать его недоверенным текстом.
- **Задача 5.** Проверка кэша при входе идёт вне хода сеанса (гонка с неверным ключом, без потери данных); подтверждение сброса всегда говорит «вместе с ключом» (исправлено после ревью Fable, M1); тест списка разрешений разбирает текст; предупреждения о неиспользуемых `edition/version` в `workspace.package`; файловая система без блокировок делает приложение непригодным (сообщение об этом есть); одинаковые ветки в блоке `keep_cache_key_aside` в `common.rs`; висячая символическая ссылка вместо основного файла трактуется как «нет файла».
- **Задача 6.** Блокировка моста до 20 с при обновлении без runner (после задачи 7 путь удалён, остаются остальные места); `clippy.toml` не запрещает `reqwest::get`, `Client::default`, `ClientBuilder::default` (`reqwest::get` запрещён после ревью Fable, M4; два других путь в `clippy.toml` назвать не может); потерянный главный ключ (`NoEntry`) даёт `keychain_unavailable`, а не «войдите паролем» (исправлено после итогового ревью, B); пробелы тестов: кэш при ротации, сбой keychain после ротации на сервере, таймаут для TOTP и стартового обновления; один тест без RED; создание пространства без runner принимало ответ портала с кодом 200 и оставляло пространство только локально (путь удалён в задаче 7, вопрос снят).
- **Задача 7.** Токены в памяти выставляются после запуска runner (первое обновление может быть перезаписано); `start_sync_task` запускает задачу до ожидания блокировки, отменённое восстановление оставляет отдельный цикл; сбой записи состояния в `start_listener` останавливает уже работающий слушатель; `stop_listener` держит `state.bridge` на всё мягкое выключение (исправлено после ревью Fable, I1: выключение ограничено 3 с); пробелы тестов выхода во время ротации; созданное пространство может остаться без строки при сбое `remember_space` (роль владельца, комментарий нужен); сбой `runner.stop()` при выходе только предупреждает, затем строки забываются; `remember_spaces` из незавершённого `sync_now`/`create_space` может вернуть строки с ключами после выхода (защитить записи остановленным runner; исправлено после итогового ревью, E).
- **Задача 8.** `poll_browser_login` может забрать новый вход после выхода и нового запуска (проверять `flow_id` и актуальность под мьютексом); `revoke_incomplete` не прерывается, вход может висеть до 20 с после выхода; `request_session` запускает отзыв и для уже законченной попытки; `pending_totp_login`/`pending_browser_login` очищаются в конце `end_session`, TOTP в этом окне может использовать законченное продолжение; тесты `incomplete_*` проверяют только `is_err()`; тестовый сервер дублирует запись заголовков; интерфейс показывает «вход остановлен» при опросе браузера, когда вход паролем удался.
- **Задача 9.** `record_cycle`/`record_sync_reports` остановленного runner могут перезаписать `SyncStatus` нового сеанса (исправлено после ревью Fable, M2); локальный сбой обновления списка (например, `keychain_unavailable`) перекрывает `session_ended` от `sync_spaces`, и выход не передаётся (исправлено после итогового ревью, F); id из списка сервера передаются через `std::sync::Mutex`; имена тестов «does not wait» допускают 8 с, проверка `POST count > sent` пропустит дублирующую отправку, тесты границ сбоя используют тестовую копию восстановления, тест журнала зависит от внутренностей tracing, тест таймаута идёт 20 с реального времени; `CollectionsPage` не опрашивает законченный сеанс.
- **Задача 10.** Подтверждение удаления хранит снимок числа зависимых правок, опрос может изменить цепочку при открытом окне (исправлено после итогового ревью, A); `discard_edit_now` сводит любую ошибку core к `edit_not_discarded`; тихие сбои чтения на экране состояний; пустое имя у пространства, отсутствующего в коллекциях; мёртвый код в тестах; повтор для недоступного пространства может ничего не показать.
- **Задача 10a.** Каждый тест раскладки запускает свою сборку vite (около 5 на прогон, таймаут 30 с, риск нестабильности в CI) — вынести в одну; `check-css` падает на `/warn/i` где угодно и дублирует проверку hex.
- **Волна исправлений.** Пока идёт остановка входа, кнопки «Войти» и «Продолжить в браузере» снова активны (исправлено после ревью Fable, M3); если после `edit_changed` правка исчезла, страница показывает «проверьте и подтвердите снова» без открытого окна; устаревший `record_cycle` (задача 9) теперь достижимее: после быстрого нового входа панель до первого цикла может показывать «сеанс завершён» (исправлено после ревью Fable, M2).
