# Этап 2Б. Синхронизация и коды ошибок сервера: план реализации

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** одна застрявшая правка или одно сломанное пространство больше не останавливают остальное, чужая версия не пропадает после смены ключей, а сохранение не ждёт отправки. Телефон показывает состояние каждого пространства и каждую застрявшую правку.

**Architecture:** Сервер называет причину отказа отдельным кодом и узнаёт точный повтор уже принятой операции до проверки роли, эпохи и лимита. Rust core превращает ответ в типизированную ошибку: временная оставляет очередь как есть, отказ задерживает только эту правку и зависящие от неё. Снимок заменяет всю подтверждённую историю элемента, а неотправленные правки остаются рядом отдельной ветвью. Отправка идёт отдельно от сохранения.

**Tech Stack:** Rust 1.100.0, Axum, SQLx (PostgreSQL 18), rusqlite 0.43 (SQLCipher), reqwest, flutter_rust_bridge 2.13.0, Flutter 3.47.0.

**Spec:** `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`, этап 2, раздел «Синхронизация»; дефекты L3 (очередь), L4, L12, L13. Интерфейсы хранилища и долги — в [плане 2А](2026-12-04-stage-2a-local-storage.md), раздел «Итоги выполнения».

## Границы

| Входит | Не входит |
|---|---|
| Сервер, Rust core, мост и экран телефона | Экран состояний, роль читателя в DAV, сброс базы на desktop — 2В |
| Desktop: общая логика из core, причина остановки в ответе «Синхронизировать» и в журнале | Движок, снимки, очередь и удаление участника при непустой очереди в web — 2Г |
| Смена ключей при создании приглашения на телефоне | Перешифровка правок, ждущих новых ключей, — этап 4 |
| Правило повтора после отказа из-за лимита | Мягкий и жёсткий лимиты, расход — этап 3 |

**Известное ограничение.** На телефоне сохранение больше не ждёт отправки, но по-прежнему ждёт, если в этот момент идёт полная синхронизация: она держит аренду сеанса. Это меняется на этапе 5 вместе с автоматической синхронизацией на переднем плане (M1).

## Global Constraints

- Действуют `AGENTS.md` и `SPEC.md`. Формат операций, снимков и DAV-ответов не меняется. Тело ошибки сервера остаётся `{code, message, request_id}`, добавляются только новые значения `code`.
- Базы, созданные после 2А, продолжают открываться. `init_schema` только создаёт недостающее, поэтому существующим таблицам столбцы не добавляются: новое хранится в новых таблицах.
- Все записи в кэш идут через `LocalCache::write`. Блокировка не реентерабельна, и во время записи нет сетевых запросов.
- Порядок блокировок PostgreSQL в `append_operation` сохраняется: операция, пространство, владелец, участник и устройство.
- Пользователю, который никогда не был участником, сервер отвечает ровно так же, как о несуществующем пространстве.
- Новый код начинается с падающего теста. Если дефект не воспроизводится, это записывается в реестр, а не исправляется вслепую.
- Изменения FRB: `flutter_rust_bridge_codegen generate`, затем `cargo fmt --all`; сгенерированное коммитится.
- WASM пересобирается один раз, в задаче 9. До неё `wasm:check` в ветке красный.
- Серверные тесты засчитываются только с настоящей PostgreSQL 18 в своём временном контейнере. Чужие контейнеры не трогать.
- Хостинг не трогать. Push, PR и слияние — только после «да» владельца.
- Коммиты заканчиваются строкой `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

Сокращения: `core` — `packages/crypto-core-lib/src`, `lbr` — `core/local_bridge_runner`, `srv` — `apps/cloud-server/src`, `mob` — `apps/dav-bridge-mobile/lib/src`, `desk` — `apps/dav-bridge-desktop/src-tauri/src`.

## Ответ на `POST /operations`

Единственная таблица правил. Задача 1 реализует сторону сервера, задача 2 — разбор, задача 5 — действие с очередью.

| Ответ | Код | Что делает клиент |
|---|---|---|
| 200, операция принята или уже была | — | снимает с очереди |
| 403 | `space_read_only`, `space_membership_ended`, `space_trashed`, `forbidden` | «заблокировано», повторяет сам |
| 429 | `quota_exceeded` | «заблокировано», повторяет сам |
| 409 | `conflict` (сервер до этого плана) | «заблокировано», повторяет сам |
| 403 | `device_revoked` | «заблокировано», только вручную |
| 409 | `operation_id_conflict` | «заблокировано», только вручную |
| 400, 413 и любой другой 4xx с телом Kamori | `invalid_request`, `payload_too_large`, неизвестный | «заблокировано», только вручную |
| 409 | `stale_key_epoch` | «ждёт новых ключей» |
| 429 | `rate_limited` | очередь не меняется, проход заканчивается для всех пространств |
| 401 после обновления токена или 401 на само обновление | — | сеанс закончился, проход заканчивается, очередь не меняется |
| нет соединения | — | очередь не меняется, проход заканчивается для всех пространств |
| таймаут, 5xx, тело не в формате Kamori при любом статусе, в том числе 200 | — | очередь не меняется, останавливается только это пространство |

«Повторяет сам»: при полной синхронизации отправляется самая старая правка каждой такой причины, не чаще раза в 15 минут. Если сервер её принял, снимаются все задержки пространства с этой причиной. Так возвращение роли, восстановление из корзины и освободившийся лимит обрабатываются одинаково, и клиенту не нужно отдельно узнавать о каждом. Это решение автора: проект требует повтора при изменении роли, статуса или лимита, а изменение лимита клиенту не видно.

## Review Focus

1. **База, созданная после 2А**, с неотправленными правками внутри. Ожидание: открывается, правки уходят. (Задача 3)
2. **Выход из аккаунта или новая конфигурация во время фоновой отправки.** Ожидание: отправка прекращается, токен завершённого сеанса не возвращается ни в память, ни в базу, старый токен не уходит второй раз. (Задача 7)
3. **Ответ потерян, затем ключи сменились, а поверх правки уже сделана ещё одна.** Ожидание: первая снимается с очереди, вторая не теряется и остаётся видимой. (Задача 4)
4. **Wi-Fi со страницей входа:** статус 200 и HTML вместо ответа. Ожидание: правка остаётся в очереди, курсор не двигается. (Задача 2)
5. **Роль забрали, потом вернули,** а в очереди цепочка правок одного элемента. Ожидание: цепочка уходит в исходном порядке. (Задача 5)

---

### Task 1: Сервер называет причину отказа и узнаёт точный повтор

**Files:**
- Modify: `srv/features/operations/{repositories,services}.rs`, `srv/features/spaces/{repositories,services}.rs` (только `list_devices`), `srv/features/common/errors.rs`
- Test: `srv/features/operations/integration_tests.rs`, `srv/features/operations/lock_regressions.rs`

**Interfaces:**
- Produces:
  - `pub(crate) enum SpaceRefusal { NoAccess, MembershipEnded, SpaceTrashed, DeviceRevoked, ReadOnly, StaleEpoch }` и `fn refusal_error(SpaceRefusal) -> ApiError` в `features/common`
  - `AppendResult::{Accepted(u64), Duplicate(u64), ConflictingDuplicate, Refused(SpaceRefusal), StorageQuotaExceeded}`
  - коды из таблицы выше; `NoAccess` остаётся `forbidden` с прежним сообщением

- [x] **Step 1: Тесты на настоящей PostgreSQL**

- `duplicate_append_still_rejects_revoked_device_member_and_stale_epoch` разделить. Отозванное устройство и бывший участник получают `Refused(DeviceRevoked)` и `Refused(MembershipEnded)`. Новый `exact_retry_survives_rotation_and_role_change`: после смены эпохи, а отдельно после понижения до читателя, повтор возвращает `Duplicate(1)`, `next_sequence` и расход не меняются.
- `exact_retry_ignores_a_full_quota`: принятая операция повторяется при исчерпанном лимите и возвращает `Duplicate`.
- `same_id_with_other_bytes_conflicts_even_after_rotation`: `ConflictingDuplicate`.
- `refusals_have_their_own_codes`: HTTP-запросы читателя, бывшего участника, участника пространства в корзине, отозванного устройства-автора при живом сеансе другого устройства, старой эпохи. Проверяются статус и `code`.
- `outsider_cannot_probe_spaces`: ответы о чужом и о несуществующем пространстве совпадают по статусу, `code` и `message` для `POST /operations`, `GET /operations` и `GET /spaces/{id}/devices`.

Run: `cargo test -p cloud-server operations` с адресом своей PostgreSQL 18, который читает `required_test_database_url()`
Expected: FAIL.

- [x] **Step 2: Реализация**

Порядок блокировок прежний: блокировка операции, строка пространства `FOR UPDATE` (теперь по `id`, без условий на статус и эпоху), владелец, затем участник и устройство `FOR SHARE`. Условия проверяются, когда все блокировки взяты, в таком порядке: членство, статус пространства, устройство-автор, точный повтор, роль, эпоха, лимит.

Предварительная проверка в сервисе нужна только для подписи. Сейчас она берёт `load_append_authorization`, который для бывшего участника, корзины и отозванного устройства одинаково возвращает `None`. Для добавления операции она заменяется своей функцией, которая возвращает ключ устройства или `SpaceRefusal`, а роль и эпоху не отклоняет. Устройство, которое принадлежит другому пользователю, даёт `NoAccess`. Отозванное устройство самого сеанса по-прежнему получает 401 раньше этого кода. Чтение операций и списка устройств различает `MembershipEnded`, `SpaceTrashed` и `NoAccess`. `load_append_authorization` для смены ключей не меняется.

- [x] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p cloud-server && cargo clippy -p cloud-server --all-targets -- -D warnings`
Expected: PASS, включая `lock_regressions` и `readiness_contention`.

`git commit -m "cloud-server: give every write refusal its own code and accept exact retries"`

---

### Task 2: Клиент читает код ошибки

**Files:**
- Modify: `lbr/cloud.rs`, `core/frb_api/transport.rs`
- Test: `lbr/cloud.rs`

**Interfaces:**
- Consumes: коды задачи 1.
- Produces:

```rust
#[derive(Debug, Clone, thiserror::Error)]
pub enum CloudError {
    #[error("the server cannot be reached")]
    Offline,
    #[error("the server limits requests")]
    RateLimited,
    #[error("the server is temporarily unavailable")]
    Unavailable,
    #[error("the session has ended")]
    SessionEnded,
    #[error("the server refused the request: {code}")]
    Refused { status: u16, code: String },
}
```

  Ошибка доступна через `downcast_ref::<CloudError>()` на всём пути от `CloudSyncClient` до вызывающего кода, как `rusqlite::Error` в 2А. Прямой транспорт телефона использует тот же разбор ответа.

- [x] **Step 1: Тесты со своим HTTP-сервером**

- `responses_map_to_typed_errors`: таблица «статус, тело, тип содержимого → ошибка» со всеми строками из раздела «Ответ на `POST /operations`».
- `captive_portal_is_not_an_acknowledgement`: 200 с HTML на `append_operation`, `fetch_operations` и `/auth/refresh` даёт `Unavailable`.
- `refused_connection_is_offline_and_a_timeout_is_not`.
- `refresh_failure_keeps_its_cause`: на `/auth/refresh` приходит 503, затем 429, затем 401. Результат — `Unavailable`, `RateLimited`, `SessionEnded`; сохранённый токен не меняется.
- `idle_connection_is_not_reused`: после простоя дольше 5 с запрос открывает новое соединение. Иначе после смены сети первый запрос может ждать таймаута 20 с на мёртвом соединении (долг из 2А).
- `parallel_unauthorized_requests_rotate_once`: два запроса одновременно получают 401, `/auth/refresh` вызывается один раз.

Run: `cargo test -p crypto-core-lib cloud`
Expected: FAIL.

- [x] **Step 2: Реализация**

Тело ошибки читается до превращения в ошибку, не больше 64 КиБ. Код признаётся, только если тело декодируется как ответ Kamori. `try_refresh_tokens` получает токен доступа, с которым запрос не прошёл, и под `refresh_lock` ничего не меняет, если текущий уже другой. Неиспользуемое соединение закрывается через 5 с (`pool_idle_timeout`).

- [x] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test -p dav-bridge-desktop`
Expected: PASS.

`git commit -m "crypto-core-lib: tell temporary server failures from refusals"`

---

### Task 3: Состояния правок в очереди (L3)

**Files:**
- Create: `lbr/outbox.rs`
- Modify: `lbr/{cache,apply,mod}.rs`
- Test: `lbr/outbox.rs`

**Interfaces:**
- Consumes: `LocalCache::{read, write}`, `apply::commit_local_operation`, `reconcile_pim_stream`.
- Produces:

```sql
CREATE TABLE IF NOT EXISTS outbox_holds (
    space_id TEXT NOT NULL,
    client_op_id TEXT NOT NULL,
    root_op_id TEXT NOT NULL,      -- правка, которую отклонил сервер
    state TEXT NOT NULL CHECK (state IN ('blocked', 'waiting_for_keys')),
    reason_code TEXT NOT NULL,
    tried_at_ms INTEGER NOT NULL,
    PRIMARY KEY (space_id, client_op_id),
    FOREIGN KEY (space_id, client_op_id)
        REFERENCES operation_outbox (space_id, client_op_id) ON DELETE CASCADE
);
```

```rust
pub enum HoldState { Blocked, WaitingForKeys }
pub(super) fn next_sendable(conn: &Connection, space_id: Uuid) -> Result<Option<OperationEnvelopeV1>>;
pub(super) fn hold(tx: &Connection, space_id: Uuid, root: Uuid, state: HoldState, reason: &str, now_ms: i64) -> Result<()>;
pub(super) fn release_reason(tx: &Connection, space_id: Uuid, reason: &str) -> Result<()>;
pub(super) fn release_blocked(tx: &Connection, space_id: Uuid) -> Result<()>;
pub(super) fn confirm(tx: &Connection, space_id: Uuid, operation_id: Uuid, space_seq: u64) -> Result<()>;
pub(super) fn discard(tx: &Connection, space_id: Uuid, operation_id: Uuid) -> Result<Vec<Uuid>>;
```

Нет строки в `outbox_holds` — правка просто ждёт отправки.

- [x] **Step 1: Тесты**

- `holding_an_edit_holds_its_descendants`: цепочка A → B → C и независимая D. После `hold(A)` у B и C то же состояние и причина, `root_op_id` равен A, `next_sendable` возвращает D.
- `new_edit_on_a_held_item_is_held_at_once`: состояние появляется в той же транзакции, что и правка.
- `confirming_an_edit_removes_it_and_frees_its_descendants`: одна транзакция; обрыв записи (триггер, как в 2А) оставляет очередь и `space_seq` прежними.
- `discard_restores_the_confirmed_version`: подтверждённая версия, поверх неё заблокированные A и B. `discard(A)` возвращает обе, в `calendars` снова подтверждённый текст, `dav_changes` содержит изменение.
- `discard_of_a_never_sent_item_removes_it` и `discard_of_a_deletion_brings_the_item_back`.
- `discard_refuses_edits_that_are_not_blocked`: и для обычной, и для ждущей ключей.
- `cache_from_stage_2a_keeps_its_outbox`: файл со схемой 2А (SQL из `bcda844`, вписан в тест) и одной правкой в очереди открывается, `next_sendable` её возвращает.

Run: `cargo test -p crypto-core-lib outbox`
Expected: FAIL.

- [x] **Step 2: Реализация**

Потомки ищутся по `operation_states.parent_operation_id` рекурсивным запросом, только среди правок в очереди. `commit_local_operation` копирует задержку родителя. `confirm` заменяет пару «подтвердить, затем удалить» и используется везде, где клиент узнаёт номер своей правки. `discard` сначала убирает строки проекции удаляемых версий, затем пересчитывает поток.

- [x] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb`
Expected: PASS.

`git commit -m "crypto-core-lib: hold refused edits together with their descendants"`

---

### Task 4: Снимки и неотправленные правки (L13)

**Files:**
- Modify: `lbr/{apply,cache,mod}.rs`, `core/pim.rs` (`assign_pim_branches`)
- Test: `lbr/durability_tests.rs`, `core/pim.rs`

**Interfaces:**
- Consumes: `outbox::{confirm, hold}` (задача 3).
- Produces: таблица `stream_checkpoints (collection_id, stream_id, covers_through_seq, PRIMARY KEY (collection_id, stream_id))`; `apply_snapshot` с прежней сигнатурой; `build_rotation_snapshots`, которому не мешает очередь.

**Правила**

1. Снимок — полное подтверждённое состояние элемента. После него подтверждёнными остаются только его вершины: корни с именами из снимка. Более старые подтверждённые версии с номером не больше `covers_through_space_seq` удаляются.
2. Неотправленная правка, родитель которой — вершина снимка, остаётся его потомком. Если родитель удалён по правилу 1, правка становится отдельным корнем без заданного имени, то есть видимой конфликтной копией. Неотправленное удаление в этом случае ничего не скрывает: остаётся версия из снимка.
3. Такую правку, зашифрованную ключом эпохи снимка или новее, клиент сам переводит в «ждёт новых ключей»: сервер бы её принял, а устройства без старой истории не смогли бы применить. Правку со старым ключом он отправляет: сервер ответит либо номером принятой, либо `stale_key_epoch`.
4. Если у подтверждаемой правки номер не больше покрытия снимка, её содержание уже учтено: правка снимается с очереди, её версия удаляется, её неотправленные потомки подчиняются правилам 2 и 3.
5. Операция или снимок из журнала, уже покрытые более новым снимком, ничего не меняют.
6. `assign_pim_branches` сначала раздаёт имена корням из снимка, затем остальным по возрастанию id. Основное имя элемента берётся из снимка: ветвь с именем по умолчанию, иначе первая по алфавиту без `.conflict-`. Поэтому элемент, созданный через DAV, не переименовывается.
7. Снимки при смене ключей строятся только из подтверждённых версий, имена считаются по ним же. Элемент, который сервер ни разу не принял, в снимки не попадает.
8. Операции в карантине пробуются снова, только если страница изменила их элемент.
9. Снимок с ошибкой данных по-прежнему останавливает своё пространство, причина — `InvalidHistory`, остальные пространства работают. Пропускать его опасно: устройство осталось бы со старой версией и при следующей смене ключей разослало бы её как текущую.

- [x] **Step 1: Тесты**

- `snapshot_keeps_both_the_remote_and_the_unsent_version`: подтверждённая H, неотправленная E поверх H, снимок с неизвестной вершиной R под именем H. Видны R под прежним именем и E под конфликтным; следующая чужая правка R′ применяется. Проверить при id H меньше и больше id R: сейчас первый случай останавливает пространство, второй показывает H лишней копией.
- `own_head_in_a_snapshot_leaves_the_outbox`.
- `lost_response_followed_by_rotation_leaves_no_edit_behind`: E принята, ответ потерян, другое устройство сделало R поверх E и сменило ключи. После снимка и ответа «уже была» очередь пуста, видна только R. То же с неотправленной F поверх E: F видна копией и ждёт новых ключей.
- `new_epoch_edit_on_a_replaced_version_waits_for_keys`.
- `unsent_deletion_does_not_hide_the_snapshot`.
- `snapshot_keeps_the_dav_name`: элемент `abc.ics` создан через DAV, снимок применён на устройстве с историей и на пустом; имя и имена новых конфликтных копий совпадают.
- `older_snapshot_and_covered_operations_change_nothing`.
- `failed_snapshot_stops_the_page_without_a_trace` из 2А остаётся без изменений.
- `rotation_snapshots_contain_only_confirmed_versions`: заблокированная, ждущая и никогда не отправленная правки не мешают и не попадают в снимок.
- `rotation_accepts_a_task_with_a_deleted_branch`: живая ветвь задачи и удалённая. Сейчас удалённая считается событием, и смена ключей должна падать с `mixed PIM resource kinds` (найдено чтением).
- `unrelated_page_does_not_retry_the_quarantine`: 500 операций в карантине, страница другого элемента; число попыток равно нулю (счётчик под `#[cfg(test)]`).
- `pim.rs`: существующий тест обратного порядка дополнить корнями из снимка и без него.

Run: `cargo test -p crypto-core-lib durability && cargo test -p crypto-core-lib branch_assignment`
Expected: FAIL.

- [x] **Step 2: Реализация**

По правилам выше. Всё выполняется внутри точки сохранения операции, как в 2А. `assign_pim_branches` общая с web, поэтому граф, который раньше обрабатывался без ошибки и без корней из снимка, обязан дать прежний результат.

- [x] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test --release -p crypto-core-lib applies_ten_thousand -- --ignored --nocapture`
Expected: PASS; 10 000 операций по-прежнему укладываются в секунды (было 1,9 с).

`git commit -m "crypto-core-lib: keep unsent edits next to a snapshot"`

---

### Task 5: Проход синхронизации по пространствам (L4)

**Files:**
- Modify: `lbr/{mod,outbox,cache,types}.rs`, `core/frb_api/{bridge,invites}.rs`, `desk/commands/bridge.rs`
- Test: `lbr/sync_tests.rs` (новый), `core/frb_api/credential_tests.rs`

**Interfaces:**
- Consumes: `CloudError` (задача 2), `outbox::*` (задача 3), снимки (задача 4).
- Produces: таблица `space_sync_status (space_id PRIMARY KEY, synced_epoch, synced_at_ms, stopped_reason)` и

```rust
pub enum SyncStopReason {
    Offline, RateLimited, Unavailable, SessionEnded,
    AccessLost, SpaceTrashed, MissingKey, InvalidHistory, Storage,
}
pub struct SyncStop { pub reason: SyncStopReason, pub message: String }
pub struct SpaceSyncReport { pub applied: u64, pub stopped: Option<SyncStop> }
pub struct SpaceStatus {
    pub space_id: Uuid,
    pub available: bool,             // false: ключа больше нет, но правки остались
    pub synced_at_ms: Option<i64>,
    pub stopped: Option<SyncStopReason>,
    pub pending: u32,
    pub blocked: u32,
    pub waiting_for_keys: u32,
}
pub struct HeldEdit {
    pub space_id: Uuid,
    pub operation_id: Uuid,
    pub title: String,
    pub deletes_item: bool,
    pub state: HoldState,
    pub reason_code: String,
    pub dependents: u32,             // сколько правок удалится вместе с этой
}
impl LocalBridgeRunner {
    pub async fn sync_spaces(&self) -> BTreeMap<Uuid, SpaceSyncReport>;
    pub async fn space_statuses(&self) -> Result<Vec<SpaceStatus>>;
    pub async fn held_edits(&self) -> Result<Vec<HeldEdit>>;
    pub async fn release_blocked_edits(&self, space_id: Uuid) -> Result<()>;
    pub async fn discard_blocked_edit(&self, space_id: Uuid, operation_id: Uuid) -> Result<u32>;
}
```

  `sync_once` и `sync_once_by_space` удаляются.

**Проход одного пространства:** получить изменения, отправить очередь, при успешной отправке получить ещё раз. Последнее нужно смене ключей: сервер требует точный последний номер. Отправка разрешена, только если `synced_epoch` равен текущей эпохе ключа, то есть последнее полное получение было уже с этим ключом; иначе правка могла бы уйти раньше, чем пришёл снимок.

- [x] **Step 1: Тесты со своим HTTP-сервером**

- `broken_space_does_not_stop_the_others`: по одному пространству на каждую причину (нет ключа эпохи, неверная подпись, 403 на чтение, 503) и исправное в конце. Исправное получает и отправляет, у остальных своя причина.
- `offline_ends_the_cycle_after_one_attempt`: три пространства, порт закрыт; одно соединение, у всех `Offline`. То же для `rate_limited` и законченного сеанса.
- `refused_edit_does_not_stop_the_queue`: по каждой строке таблицы ответов; независимая правка отправлена, зависимая нет.
- `stuck_space_still_receives_changes`.
- `returned_role_sends_the_chain_in_order`: цепочка из трёх правок, `space_read_only`, затем сервер снова принимает. Раньше 15 минут повтора нет, после них уходит первая, затем остальные по порядку. Время передаётся в тесте.
- `manual_release_sends_at_once`, в том числе причины «только вручную».
- `edit_made_before_the_first_pull_with_a_new_key_waits_for_it`: ключ новой эпохи зарегистрирован, снимок ещё не получен. Первый запрос — `GET /operations`, не `POST`.
- `crash_between_the_answer_and_the_dequeue_is_harmless`: запись подтверждения обрывается, следующий проход получает «уже была» и снимает правку.
- `status_survives_a_restart`, `edits_of_a_lost_space_stay_listed`.
- `credential_tests.rs`, `native_invite_ignores_other_stopped_spaces`: приглашение создаётся, если остановлено чужое пространство; если остановлено своё или в нём есть ещё не отправленные (не задержанные) правки, возвращается ошибка и `/rotate-key` не вызывается.

Run: `cargo test -p crypto-core-lib sync_tests && cargo test -p crypto-core-lib --features frb native_invite`
Expected: FAIL.

- [x] **Step 2: Реализация**

`discard_blocked_edit` и `release_blocked_edits` берут `outbox_flush_lock`. Заголовок задержанной правки берётся из её версии, для удаления — из версии родителя. Desktop записывает результаты исправных пространств; `sync_now` возвращает ошибку с первой причиной, если остановилось хотя бы одно, фоновый цикл пишет причину в журнал.

- [x] **Step 3: Проверить и сделать коммит**

Run: `cargo test -p crypto-core-lib && cargo test -p crypto-core-lib --features frb && cargo test -p dav-bridge-desktop && cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS.

`git commit -m "crypto-core-lib: sync every space on its own and report why one stopped"`

---

### Task 6: Обновление ключей не ломается из-за одного пространства (L4)

**Files:**
- Modify: `core/frb_api/{devices,types}.rs`, `desk/commands/auth.rs`
- Test: `core/frb_api/credential_tests.rs`, тесты `desk/commands/auth.rs`

**Interfaces:**
- Consumes: `CloudError` (задача 2).
- Produces: поведение без новых типов в FRB.

**Правила.** Временная ошибка прерывает всё обновление, прежние ключи остаются. Отказ сервера сохранить пакет ключей для одного пространства не мешает им пользоваться: пакет отправится в следующий раз. Если пакет пространства не расшифровывается, остаётся прежняя запись с тем же id; без неё пространство пропускается с записью в журнал. Пространство, которого нет в ответе `/spaces`, убирается, как сейчас.

- [x] **Step 1: Тесты для телефона и desktop**

- `one_damaged_key_package_keeps_the_other_spaces`: три пространства, у второго испорченный пакет. Первое и третье доступны, второе сохраняет прежний ключ.
- `refused_package_upload_keeps_the_space`.
- `temporary_failure_changes_no_keys`: 503 на втором пространстве; ключи и список прежние.

Run: `cargo test -p crypto-core-lib --features frb key_package && cargo test -p dav-bridge-desktop`
Expected: FAIL.

- [x] **Step 2: Реализация, проверка и коммит**

Run: команды задачи 5
Expected: PASS.

`git commit -m "crypto-core-lib: keep provisioning the other spaces when one fails"`

---

### Task 7: Сохранение не ждёт отправки (L12)

**Files:**
- Modify: `lbr/{mod,dav,cloud}.rs`, `core/frb_api.rs`, `core/frb_api/{bridge,state}.rs`, сгенерированный FRB-код, `mob/rust/*.dart`, `mob/state/bridge_controller.dart`, `desk/commands/{auth,bridge}.rs`
- Test: `lbr/sync_tests.rs`, `core/frb_api/credential_tests.rs`, `apps/dav-bridge-mobile/test/bridge_controller_test.dart`

**Interfaces:**
- Consumes: проход отправки (задача 5).
- Produces:
  - `LocalBridgeRunner::send_pending(&self) -> BTreeMap<Uuid, SpaceSyncReport>`: отправляет очередь; пространство без полного получения с текущим ключом сначала получает изменения
  - `LocalBridgeRunner::stop_sending(&self)`: запрещает новые отправки этому runner и ждёт конца текущей
  - FRB `mobile_send_pending() -> Result<(), String>`, Dart `RustBridgeApi.sendPending()`

- [x] **Step 1: Тесты**

- `saving_does_not_wait_for_the_server`: сервер принимает соединение и молчит. Четыре пути записи (телефон: сохранить и удалить; DAV: `PUT` и `DELETE`) завершаются меньше чем за секунду, правка видна и стоит в очереди. Затем сервер отвечает, и очередь пустеет без нового действия.
- `native_second_save_does_not_wait_for_the_first_to_be_sent`.
- `native_signout_during_sending_leaves_no_credentials`: сервер задерживает ответ `/auth/refresh`, пользователь выходит. Токенов нет ни в `MOBILE_REFRESH_TOKEN`, ни в `runtime_credentials`.
- `native_reconfigure_during_sending_never_repeats_a_token`: новая конфигурация во время смены токена; каждый токен отправлен на `/auth/refresh` только с одним номером попытки.
- `native_reset_waits_for_sending`.
- `native_sending_rotates_at_most_once_per_call`: сервер снова отвечает 401 после первой смены; вызов заканчивается, очередь цела.
- Dart: `save returns before sending ends`, `rotated token is stored after every pass` (два прохода подряд, каждый со сменой токена: в хранилище вторая пара, ни один токен не отправлен дважды), `edits made while sending are sent afterwards`, `sign-out during sending keeps the token storage empty`.

Run: `cargo test -p crypto-core-lib --features frb sending`; `flutter test test/bridge_controller_test.dart`
Expected: FAIL.

- [x] **Step 2: Реализация**

Пути записи заканчиваются фиксацией транзакции. Обработчик DAV запускает отправку отдельной задачей, из `PutResult` уходят `cloud_space_seq` и `cloud_pushed`. `mobile_send_pending` не берёт `MOBILE_RUNTIME_LEASE` и не держит `MOBILE_RUNNER` во время запросов. Dart вызывает её без ожидания после сохранения и удаления, одновременно идёт не больше одной, новая правка просит ещё один проход. После каждого вызова, до следующего прохода, Dart на короткое время берёт аренду и сохраняет токен. Поэтому защищённое хранилище отстаёт от базы не больше чем на одну смену: отставание на две 2А отклоняет, и пришлось бы входить заново.

`stop_sending` вызывается в каждом месте, которое заменяет, забирает или останавливает runner: выход, новая конфигурация, импорт другого токена, сброс базы, остановка моста и выход на desktop. Оно дожидается и смены токена, которая уже началась в фоновом потоке, и только потом стираются учётные данные.

- [x] **Step 3: Проверить и сделать коммит**

Run: команды задачи 5, `flutter analyze && flutter test`
Expected: PASS, включая `dav_conformance`.

`git commit -m "crypto-core-lib: send edits after saving them, not while"`

---

### Task 8: Состояния на телефоне

**Files:**
- Create: `mob/ui/held_edits_screen.dart`, `apps/dav-bridge-mobile/test/held_edits_screen_test.dart`
- Modify: `core/frb_api.rs`, `core/frb_api/{bridge,types}.rs`, сгенерированный FRB-код, `mob/rust/*.dart`, `mob/models/bridge_models.dart`, `mob/state/{bridge_state,bridge_controller}.dart`, `mob/services/background_sync_service.dart`, `mob/ui/dashboard_screen.dart`, `mob/i18n/app_localizations.dart`
- Test: `apps/dav-bridge-mobile/test/{bridge_controller_test,widget_test}.dart`, тесты фоновой задачи

**Interfaces:**
- Consumes: `space_statuses`, `held_edits`, `release_blocked_edits`, `discard_blocked_edit` (задача 5), `sendPending` (задача 7).
- Produces: FRB `mobile_sync_now() -> MobileSyncResult { applied: u64, retry_later: bool }`, `mobile_space_statuses()`, `mobile_held_edits()`, `mobile_release_blocked_edits(space_id)`, `mobile_discard_blocked_edit(space_id, operation_id) -> u32`; одноимённые методы Dart и поля `BridgeState.spaceStatuses`, `BridgeState.heldEdits`.

**Что видит пользователь**

| Состояние | Русский | English |
|---|---|---|
| всё отправлено | «Синхронизировано» и время | “Synced” and the time |
| есть очередь | «Не отправлено: N» | “Not sent: N” |
| есть заблокированные | «Заблокировано: N» | “Blocked: N” |
| ждут ключей | «Ждут новых ключей: N» | “Waiting for new keys: N” |
| остановлено | «Остановлено: » и причина | “Stopped: ” and the reason |
| пространства больше нет | «Пространство недоступно» и число правок | “Space unavailable” and the number of edits |

Строка пространства на главном экране открывает список задержанных правок: название, «изменение» или «удаление», причина словами. У заблокированных есть «Повторить» (для пространства) и «Удалить правку». Подтверждение удаления называет число зависимых правок, действие по умолчанию — «Отмена». У ждущих ключей кнопок нет, есть пояснение: «Ключи пространства сменились, пока правка не была отправлена. Она остаётся на этом телефоне». У каждого кода из таблицы ответов своя фраза на двух языках, у неизвестного — общая фраза с кодом.

- [x] **Step 1: Тесты**

- Контроллер: `one stopped space is not a failed sync` (ошибки нет, `lastSyncAt` обновлён, у пространства причина); `discarding reloads items and statuses`; `retry releases and sends`; `statuses are loaded after restore without a network`.
- Экран: каждая строка таблицы на русском и английском; подтверждение с числом зависимых; отмена ничего не вызывает; у ждущих ключей нет кнопок; увеличенный шрифт не ломает строку.
- Фоновая задача: `background sync retries after a temporary stop` (`false`) и `does not retry because of a blocked edit` (`true`).

Run: `flutter test`
Expected: FAIL.

- [x] **Step 2: Реализация**

`retry_later` истинно для `Offline`, `RateLimited`, `Unavailable`. Законченный сеанс по-прежнему возвращается ошибкой. Мок моста хранит состояния, чтобы экран можно было посмотреть в отладочной сборке. Снимок экрана на русском и английском приложить к отчёту задачи.

- [x] **Step 3: Проверить на эмуляторе и сделать коммит**

Run: `cargo test -p crypto-core-lib --features frb`, `flutter analyze && flutter test`, `integration_test/cache_path_test.dart` на `Pixel_9a` с `KAMORI_USE_MOCK_RUST=false`
Expected: PASS.

`git commit -m "mobile: show the state of every space and the edits that are stuck"`

---

### Task 9: Документы, WASM и полная проверка

**Files:**
- Modify: `SPEC.md` (§5 и §6), `docs/superpowers/specs/2026-12-03-kamori-completion-design.md` (реестр), `apps/web-frontend/src/lib/wasm/**`, этот план («Итоги выполнения»)

- [x] **Step 1: Документы**

SPEC §5: коды отказа, порядок проверок, точный повтор после смены эпохи. SPEC §6: состояния очереди, правила снимка из задачи 4, отправка после сохранения, повтор раз в 15 минут. В реестре у L4, L12 и L13 указать, что сделано здесь, а что остаётся в 2В и 2Г.

- [x] **Step 2: WASM**

Пересобрать командами задачи 8 плана 2А (`wasm-bindgen-cli` 0.2.130 во временной папке, Rust 1.100.0).

Run: `bun run wasm:check && bun run --filter web-frontend check && bun run --filter web-frontend test:unit`
Expected: PASS. Web работает с новым сервером без изменений: он читает только статус и `message`.

- [x] **Step 3: Полная проверка**

Run: `cargo fmt --all -- --check`; clippy для workspace и для `crypto-core-lib --no-default-features --features frb`; `bun run verify` с PostgreSQL 18; `flutter analyze && flutter test`; тест на эмуляторе; `bun run acceptance:smoke`; release APK.
Expected: PASS, `apps/dav-bridge-desktop/dist/.gitkeep` на месте, рабочая копия чистая.

- [ ] **Step 4: Коммит, затем независимое ревью всей ветки** (коммит сделан; ревью всей ветки ещё впереди)

`git commit -m "docs: describe sync states and write refusals"`

**Готово, когда:**
- при одном сломанном пространстве остальные получают и отправляют изменения;
- правка поверх застрявшей не отправляется раньше неё, а независимая отправляется;
- устройство с неотправленной правкой после чужой смены ключей показывает обе версии, после удаления своей — чужую, и следующие чужие правки применяются;
- потерянный ответ с последующей сменой ключей не оставляет правку в очереди;
- владелец с застрявшей правкой может сменить ключи с телефона, создав приглашение; цена: после смены правка ждёт новых ключей и остаётся на телефоне до этапа 4, а элемент с этого телефона до других устройств не доходит; удаление участника в web — 2Г;
- сохранение на телефоне и через DAV завершается при молчащем сервере;
- телефон объясняет каждую остановку и позволяет повторить или удалить заблокированную правку;
- CI и аудит проходят на одном коммите.

## Итоги выполнения (2026-12-04)

Задачи 1–8 выполнены в ветке `feat/stage-2b-sync`, каждая прошла ревью без открытых замечаний; задача 9 — этот коммит. Перед ней в ветку слит `main` (`038d23a`, обновление зависимостей, PR #180), конфликтов не было. Решение о слиянии ветки в `main` принимает владелец; push, PR и слияние не выполнялись.

**Решения, принятые по ходу**

| Решение | Почему | Чем грозит, если неверно |
|---|---|---|
| Снимок принимается сервером только при смене ключей (`400 invalid_request` на `POST /operations`) | ни один клиент не отправляет снимки иначе, а по правилу 1 любой редактор мог бы молча стереть подтверждённые версии | не найдено |
| Элемент, известный устройству лишь частично (операция в карантине выше его снимка или пропущенная часть журнала без нового снимка), не отправляется снимком, а называется в смене ключей как находящийся в карантине | иначе устройство с пробелом разослало бы старую версию как полное состояние, и остальные удалили бы новую | новое устройство не получает такой элемент, пока смену ключей не выполнит устройство, которое знает его полностью; ничего не удаляется |
| Старый тест `failed_snapshot_stops_the_page_without_a_trace` оставил имя и проверки, но получил другой запуск (вершина снимка принадлежит другому элементу) | прежний вход и есть дефект L13, который правило 1 требует обработать успешно | нет, правило 9 покрыто теми же проверками |
| Повтор после отказа делается не чаще раза в 15 минут на пространство и причину; неудачный повтор обновляет время у всех задержек с этой причиной | иначе каждый цикл отправлял бы следующую правку | возвращение роли замечается до 15 минут позже |
| `conflict` от старого сервера остаётся «заблокировано, повторяет само» | так сказано в таблице плана; устаревшую эпоху снимет обновление сервера | повтор раз в 15 минут против старого сервера |
| Ответ 429 без тела Kamori и 401 без тела Kamori считаются временными (`Unavailable`): останавливается одно пространство, ключ доступа не меняется | таблица плана: тело не в формате Kamori при любом статусе — временная ошибка; сервер свои ответы всегда снабжает телом | за ограничивающим прокси лишние запросы в цикле; 401 без тела повторяется, а не завершает сеанс |
| Функции `transport.rs` возвращают типизированную ошибку внутри `anyhow`, вызывающий превращает её в строку на своей границе | задача 6 читает её в `devices.rs` | нет |
| Пока проход остановлен, отправка в этом цикле не идёт; сохранение позже в пространстве с неизменным ключом может отправить правку (пропуск определяет `synced_epoch`) | «пространство получено со своим текущим ключом» — единственное условие, которое проверяется перед отправкой | правка уходит при остановленной истории; другие устройства применяют её обычным порядком |
| Перед отправкой пространство получается целиком с текущим ключом, а свои правки отправляются раньше повторов отказанных | правка поверх заменённой версии принимается сервером, но другие устройства её не применят; одна повторяемая правка без ответа не должна занимать очередь | нет |
| `synced_epoch` записывается, даже если снимок попал в карантин | такой элемент неполон на всех устройствах, и ничего не удаляется | правки этого элемента на других устройствах остаются в карантине |
| Пространство, которое есть в `/spaces`, но без пригодного пакета ключей для текущей эпохи, оставляет прежнюю запись, ключ и начало синхронизации; удаляется только пространство, которого в списке нет | офлайн-данные не должны пропадать из-за одного повреждённого пакета; с новым началом телефон пропустил бы читаемую историю | пространство остановится с `MissingKey`; имя на телефоне заменяется прежним или заполнителем |
| Правка принадлежит устройству, которое её подписало (`author_device_id`); телефон показывает, считает и удаляет только правки своей идентичности | кэш телефона один на все аккаунты, и после смены аккаунта чужие неотправленные правки были видны и удалялись | если на телефоне два аккаунта с общим пространством, правки одного аккаунта в очереди другого могут быть посчитаны без карточки |
| После смены аккаунта на телефоне чужие правки остаются в очереди, их не видно и нельзя удалить; в общем пространстве их число может быть показано без карточки; отменить правку с чужой в цепочке нельзя | так никто не удаляет чужую неотправленную работу | чужая правка остаётся, пока тот аккаунт её не отправит или не удалит |
| Правки пространства, которого сервер больше не называет, отмечаются как «заблокировано» с кодом `forbidden`; кнопки «Повторить» для недоступного пространства нет | иначе они невидимы и не удаляются; если пространство вернётся, их отправит обычный повтор | неверный список сервера показывает правки заблокированными до следующей синхронизации |
| Блокировка отправки при записи удержаний убрана; удержание ничего не делает для правки, ушедшей из очереди, а подтверждение снимает его | обновление списка пространств ждало проход отправки | правка показывается заблокированной, пока не придёт её ответ |
| Статические `MOBILE_LISTED_SPACES` убраны: после настройки синхронизации живой runner всегда есть, без него следующее обновление удержит правки | один путь вместо двух | такие правки показываются «не отправлено» на одно обновление дольше |
| Ожидающие правки зарегистрированных пространств считаются в SQL без учёта автора | сохранение не должно расшифровывать всю очередь, а защита приглашения должна видеть все | на общем телефоне число ожидающих может включать чужие правки, без названий |
| Проход повторяется сразу, только если был остановлен, во время него пришёл новый ключ или лимит одной замены токена прервал его после хотя бы одной отправки; любой другой сбой оставляет правку до следующего сохранения, синхронизации или фоновой синхронизации | это максимум, что можно гарантировать в 2Б; автоматическое повторение появится с M1 в этапе 5 | правка, сохранённая во время сбоя сервера, ждёт следующего действия, как и прежде |
| Выход из аккаунта прекращает отправку до очистки данных входа | иначе отправка, начатая раньше, может вернуть токен завершённого сеанса в память или базу | закрыто тестами |
| Смена ключей при создании приглашения на телефоне допустима при застрявших правках и отказывает, пока есть ожидающие (ещё не отправленные) | сервер берёт только текущий ключ, и ожидающая правка осталась бы старой | пользователю предлагается синхронизироваться и повторить; застрявшая правка после смены ключей при следующей попытке получает `stale_key_epoch`, становится «ждёт новых ключей» и остаётся на телефоне до этапа 4, а новые правки того же элемента наследуют задержку, поэтому элемент с этого телефона до других устройств не доходит |
| Состояния читаются после каждой локальной записи и каждого изменения списка пространств, а не только после прохода; новый вход стирает причину `session_ended` | «Синхронизировано» сразу после сохранения вводило в заблуждение | лишнее чтение из базы |
| Неудавшееся удержание правок не прерывает обновление списка пространств; неудачный вход очищает состояния и задержанные правки в Dart | обновление ключей не должно зависеть от пометки правок | правки показываются «не отправлено» до следующего обновления |
| `held_edits` перечисляет только корни (правки, у которых `client_op_id` равен `root_op_id`), зависимые считаются в `dependents`, а `SpaceStatus` считает все правки | пользователь действует над отказанной правкой, зависимые следуют за ней | другой состав списка на экране |
| `release_blocked_edits` только снимает задержку, отправляет вызывающий (`sendPending`) | один путь отправки | один лишний вызов |
| `confirm` в `outbox.rs` применяет правило 4, поэтому задача 4 меняет этот файл | иначе подтверждение не знало бы о покрытии снимком | нет |
| Правка, ждущая новых ключей, не удаляется пользователем, этап 4 перешифровывает и отправляет её сам (решение владельца) | пользователь не должен терять данные; `discard` принимает только заблокированные правки, а на экране у такой правки нет кнопки удаления | до этапа 4 такая правка остаётся на телефоне |
| Коммиты задач 6 и 8 сохраняют строку соавтора Sonnet | строка называет модель, которая их написала | только история ветки |
| Ветка будет слита одним коммитом | организация работы | только история ветки |
| Важные замечания задачи 9 и мелкие неточности формулировок исправлены одним кругом вместе с замечаниями ревью всей ветки | иначе одни и те же файлы менялись бы дважды | нет, до слияния ничего не выпускалось |
| Публичные документы описывают ограничение «устройство, начавшее после неполной смены ключей, не может сменить их само» только по следствию и выходу из него | репозиторий открыт, а вопрос закрывается только на этапе 4 | у читателя меньше подробностей |
| Последний круг исправлений менял только документы; остальные замечания ревью всей ветки к коду мелкие и отложены | они названы выше с этапом, к которому относятся | они ждут своих этапов |
| Шесть последних неточностей в `SPEC.md` исправлены без нового круга ревью, каждая сверена с кодом | формулировки точные, код не менялся | неточная фраза в `SPEC.md` |

**Мелкие замечания, оставленные как есть**

- Сервер: нет теста точного повтора через HTTP после смены ключей или понижения роли; не проверен участник, пишущий с чужого устройства; тест порядка проверок покрывает роль, эпоху и лимит, но не бывшего участника пространства в корзине, отозванное устройство в корзине и повтор в корзину; лимит проверяет только счётчик пространства, а не `users.operation_bytes`; `lock_regressions.rs` принимает любой `Refused`; вводящее в заблуждение имя и комментарий у `check_membership`; лишний `expect` и ранний путь в `spaces/services.rs`; `KAMORI_MAX_SNAPSHOT_BYTES` теперь ничего не ограничивает (config, README, `infra`).
- Rust core, очередь: `next_sendable` сортирует правки пространства при каждом вызове (план запроса: временное B-дерево для `ORDER BY`); `next_sendable` и повтор не фильтруют по автору, поэтому один аккаунт на общем телефоне может отправить чужую правку и получить `forbidden`; правка, сделанная из чужой заблокированной, считается без карточки; удержание `stale_key_epoch` при применении берёт время из системных часов напрямую; повтор, не получивший ответа, откладывает повторы по другим причинам того же пространства.
- Rust core, история: удалённая задача становится событием после второй смены ключей; страж `!is_covered(.., skipped)` без теста; карантин пространства декодируется целиком на каждой изменяющей странице; каталог ключей подписи читается раз на получение, поэтому устройство, присоединившееся во время долгой выгрузки, до следующего цикла выглядит как `InvalidHistory`.
- Клиент и обновление токена: тест повтора с тем же request id использует постоянный источник id; тест простоя не доказывает, что `client_builder()` применяет 5 с; прямой путь обновления без тестов 503 и 429; сообщения ошибок повторяются; комментарий о `Offline` неточен; прямой путь обновления в `devices.rs` возвращает старый токен доступа после отказа, следовавшего за заменой; `send_checked` повторяет `checked` из `transport.rs`; файлы `frb_api` лежат вне `cargo fmt` из-за `include!`.
- Тесты: неиспользуемые остатки в `sync_tests.rs`; нет теста строки главного экрана с крупным шрифтом.
- Desktop: журнал пишет предупреждение на пространство и итог цикла; без сети не сохраняется причина остановки; порядок действий при выходе покрыт тестами только для самого выхода; `sync_now` может показать внутренний маркер повтора; сервер может оставить сеанс, если выход следует за отказавшей заменой токена; `MOBILE_RUNNER` может ждать `refresh_lock` при смене runner; цикл DAV не проверяет остановку перед повтором.
- Телефон: «Заблокировано: 3» открывает одну карточку; `gaveUp` считает недоступные пространства; «Повторить» и «Удалить» могут ждать проход, держащий сеанс; одинаковые подписи кнопок «Удалить»; строки без признака, что открываются; английский текст ошибок в русском экране.
- Задача 6: возврат на пакет восстановления не покрыт тестом и не пишется в журнал; тест сбоя desktop проверяет только `is_err()`; имя из одних пробелов у сохранённой записи не отфильтровано.

**Перенесено в следующие планы**

- **2В (desktop):** пути `commands/auth.rs` вне runner не разбирают ошибки по типам; `next_sendable` и повтор не фильтруют по автору; запуск выходит из аккаунта при 503 после обновления токена (`desk/commands/auth.rs:616-630`, L7); восстановление сеанса ждёт без предела, если вход завис при обновлении ключей; зависший вход по паролю не завершается выходом; `browser_login_poll` может оставить сеанс на сервере; токен обновления без токена доступа остаётся в памяти после отказа от восстановления и мешает настройке; экран состояний, роль читателя в DAV и сброс базы остаются в 2В, как в границах плана.
- **2Г (web):** обязательно — смена ключей в web (`AppWorkspace.svelte:1818-1830`) строит снимок каждого известного элемента и не учитывает карантин: подтверждённые версии могут быть стёрты. Web оставляет у известных вершин старые версии и не создаёт для них начальных ветвей, поэтому имена одного элемента в web и на других устройствах могут различаться. Удаление участника при непустой очереди остаётся там же. Снимок, приходящий в web на элемент с неотправленной правкой, по-прежнему пропускается (L13).
- **Этап 3:** `KAMORI_MAX_SNAPSHOT_BYTES` ничего не ограничивает.
- **Этап 4:** устройство, которое не знает всех потоков журнала, не может сменить ключи: сервер требует все потоки (`srv/features/spaces/repositories.rs:826-841`) и отвечает 400; выход — смена ключей устройством, которое знает всю историю. Элемент, созданный заново под тем же именем DAV на устройстве, не знающем его потока, может уйти без прежней версии. Кэш, созданный в 2А, не хранит пропущенных частей журнала, поэтому смена ключей с него может отправить старую версию как полную (`lbr/cache.rs`, `incomplete_streams`). Решение владельца: правки, ждущие новых ключей, зависящие от них правки и заблокированные правки со старым ключом перешифровываются текущим ключом и отправляются сами, удалять их пользователь не может и не должен; три обязательных случая (владелец создаёт приглашение при заблокированной правке; участник сохраняет до получения нового ключа; родитель неотправленной правки заменён снимком) записаны в этапе 4 проекта.
- **Этап 5:** M1 заменит остаточное ожидание сохранения на телефоне во время полной синхронизации и добавит автоматический повтор после сбоя; кроме того, таймаут не заканчивает цикл, поэтому молчащие пространства ждут по очереди, сохранённая причина остановки живёт после успешной отправки до следующей полной синхронизации, ручная синхронизация на телефоне обрывается при мгновенном сбое обновления ключей, а `held_edits` читается после каждого сохранения.
- **Этап 3:** запись, отклонённая из-за роли или эпохи, блокирует строку пространства на время проверки.

**Результат ревью всей ветки.** Критических замечаний нет; одно важное — правки, ждущие новых ключей, которые пользователь не может удалить и которые не уходят до этапа 4. Владелец решил: удаление не добавляется, этап 4 перешифровывает и отправляет такие правки сам. Решением владельца Kamori не используется до этапа 4, а выпуск откладывается до конца всех этапов (решение 10 проекта).

**Проверка**

| Команда | Результат |
|---|---|
| `git merge --no-ff origin/main` (`038d23a`) | без конфликтов |
| `cargo fmt --all -- --check` | чисто |
| `cargo clippy --workspace --all-targets -- -D warnings` | без предупреждений по коду; манифесты дают предупреждения: неиспользуемые `edition` и `version` в `workspace.package`, неиспользуемые зависимости `argon2`, `axum-extra`, `dashmap` (cloud-server) и `sha2_opaque` (crypto-core-lib), отложено |
| `cargo clippy -p crypto-core-lib --no-default-features --features frb --all-targets -- -D warnings` | без предупреждений по коду; только предупреждения манифеста workspace |
| `bun run verify`, PostgreSQL 18.7 в своём контейнере | PASS: cloud-server 171, crypto-core-lib 307 + 1 ignored (замер 10 000 операций), dav_conformance 15, Flutter analyze без замечаний, Flutter 206, web 75 (`bun test`) и 4 (Playwright), admin 4 (`bun test`) и 2 (Playwright), desktop 6 |
| `cargo test --workspace`, PostgreSQL 18.7 | PASS: 171, 234 + 1 ignored, 15, 2, 1, 2, 39 |
| `cargo test -p crypto-core-lib --features frb` | PASS: 307 + 1 ignored, 15, 2, 1, 2 |
| `cargo test --release -p crypto-core-lib applies_ten_thousand -- --ignored` | PASS: 10 000 операций за 2,08 с (0,208 мс на операцию; в 2А было 1,9 с); страница из 200 операций — медиана 40,5 мс |
| `bun run wasm:check`, `web-frontend check`, `test:unit` | PASS: 0 ошибок, 75 тестов |
| WASM: `wasm-bindgen-cli` 0.2.130, Rust 1.100.0 | пересобран один раз; `crypto_core_lib_bg.wasm` и `manifest.json` обновлены |
| `flutter analyze && flutter test` | без замечаний; 206 тестов |
| `integration_test/cache_path_test.dart` на `Pixel_9a`, `KAMORI_USE_MOCK_RUST=false` | PASS: 2 теста, только проверка пути кэша; синхронизация 2Б на эмуляторе не проверялась; `native_services_test.dart` не запускался, его автор требует чистый отдельный эмулятор |
| `flutter build apk --release` | собран, 105,1 МБ; не публиковался и не устанавливался |
| `bun run acceptance:smoke` | PASS: 6 тестов, стек в своих контейнерах и тома проекта `kamori-acceptance`, после проверки удалены |
