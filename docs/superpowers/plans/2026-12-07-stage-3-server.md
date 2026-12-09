# Этап 3. Сервер: план реализации

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** сервер Kamori честно считает место в журнале, переживает сбой Valkey, корректно останавливается, чистит растущие таблицы, меняет ключи пакетными запросами в пределах клиентского таймаута, а CI сам собирает модули WASM в закреплённом образе и проверяет сгенерированные файлы FRB.

**Architecture:** Серверные исправления идут по одному на задачу, каждое с тестом на настоящей PostgreSQL 18 или Valkey 9. Мягкий предел журнала (90 %) соблюдает ядро (runner), поэтому одно правило действует в web, на телефоне и в DAV; жёсткий (100 %) — сервер. Клиентские задачи (ядро, web, desktop, телефон) идут отдельным PR после серверных. Сборка WASM переезжает в образ linux/amd64, и только его байты попадают в main.

**Tech Stack:** Rust 1.100.0, axum 0.8, tower-http 0.7, sqlx 0.9, redis 1.6 (`tokio-comp`, `connection-manager`), PostgreSQL 18, Valkey 9, wasm-bindgen 0.2.130, LLVM 23.1.6, flutter_rust_bridge 2.13.0, Bun 1.4.5, Playwright 1.65.1, Flutter 3.47.0, Go (infra).

**Spec:** `docs/superpowers/specs/2026-12-03-kamori-completion-design.md`: «Решения владельца», «Этап 3. Сервер» с «Готово, когда», «Этап 3Б» (зависит от W18), строки реестра S1–S12, D6, D9, W15, W18, W20, W27 и «Переносы из плана 2Б» → «Этап 3». План проверен моделью Fable в четыре прохода (11 важных и 15 мелких замечаний, оценка решений владельца, финальная проверка, ревью перед выполнением: 9 важных и 17 мелких); все учтены, решения — в «Итогах».

## Границы

| Входит | Не входит |
|---|---|
| Все пункты «Этапа 3» и строки реестра S1–S12, D6, D9, W15, W18, W20, W27 | Хостинг, `pulumi up`, развёртывание, удаление ресурсов (решение 2, этап 7) |
| Переносы 2Б: мёртвый `KAMORI_MAX_SNAPSHOT_BYTES`, отказ по роли или эпохе под блокировкой пространства | Новый протокол смены ключей и поэтапная смена (этап 4, ROADMAP) |
| Мягкий предел в ядре и тексты отказа в web и на телефоне | Показ расхода места в интерфейсах (этап 5) |
| Правки `infra/` и `deploy/` (разрешены этапу 3 текстом этапа 7) | D7 (этап 5) и D8 (этап 4, подплан 5): решение владельца 7 декабря 2026 |

Настоящих данных нет (решения 4 и 10): новые миграции не переносят и не чинят старые данные, удалённые настройки не нужно поддерживать.

## PR и модели

| PR | Задачи | Исполнитель | Готово, когда |
|---|---|---|---|
| 1. Сборка | 1–2 | Opus (цепочка поставки) | задание `wasm` зелёное на PR, повторный запуск даёт те же байты (критерий W18) |
| 2. Сервер | 3–11 (с 8a и 8b) | Sonnet: 3, 4, 5, 6, 9, 10, 11; Opus: 7, 8a, 8b (порядок блокировок, гонки, допуск больших запросов) | все серверные тесты на PostgreSQL и Valkey зелёные, замеры задачи 8a записаны; ревью безопасности серверных тем (Fable) — до push PR 2 |
| 3. Клиенты и документы | 12–18 | Opus: 12, 13, 15, 17 (ядро, логика ведущей вкладки); Sonnet: 14, 16, документы задачи 18 | полная проверка задачи 18; итоговое ревью и ревью безопасности — Fable |

**Этап 3Б начинается только после слияния всех трёх PR этапа 3** (порядок спецификации: 3Б идёт после этапа 3; решение контроллера 7 декабря 2026), поэтому пути задач 12, 13, 15 и входы WASM не сдвигаются. Ревью каждой задачи делает модель, отличная от исполнителя. Повторный push байтов из артефакта CI в уже одобренный PR нового «да» не требует. Push, PR и слияние каждого PR — только после «да» владельца. Последний коммит каждого PR несёт байты модулей WASM из образа (задание `wasm` входит в `required`).

## Global Constraints

- Действуют `AGENTS.md` и `SPEC.md`: MessagePack с байтовыми полями (`serde_bytes`), регистрация только в web, телефон без localhost DAV, приглашения от 15 минут до 7 дней.
- Хостинг не трогать: никаких `pulumi up`, деплоя и действий с ресурсами. PR не ждут ручных проверок.
- Пользователь не теряет данные: ни одна задача не удаляет неотправленные правки, локальные кэши и поколения кэша web; отказ показывается до того, как правка принята, и набранный текст остаётся в форме.
- Смена ключей: делается только то, что переживёт переписывание протокола в этапе 4 — пакетные запросы, проверка подписей вне блокировок, таймауты, повторяемый замер, клиентский таймаут и точный повтор с тем же `rotation_id`.
- **Тесты с базой.** Только на одноразовых контейнерах Podman (`/opt/podman/bin/podman`):
  - `podman run -d --name kamori-stage3-test-db -e POSTGRES_USER=kamori -e POSTGRES_PASSWORD=kamori-ci -e POSTGRES_DB=kamori_ci -p 127.0.0.1:55432:5432 docker.io/library/postgres:18-alpine`
  - `podman run -d --name kamori-stage3-test-valkey -p 127.0.0.1:56379:6379 docker.io/valkey/valkey:9-alpine@sha256:ee91f7a174ac4d6a6b0685b3a60e321f0a9dbbb691f9b0e285be2ba1d1be8328 valkey-server --save "" --appendonly no`
  - `DATABASE_URL=postgres://kamori:kamori-ci@127.0.0.1:55432/kamori_ci KAMORI_TEST_VALKEY_URL=valkey://127.0.0.1:56379/0 cargo test --workspace`
  - Контейнеры lukero-sdd-test-db, darilist-dev-db-1, campaigns, tempo_campaigns, lukero-local-db, deploy-db-1, ta-firm-payments-challenge-db-1 не трогать никогда. Удалять только свои: `podman rm -f kamori-stage3-test-db kamori-stage3-test-valkey`.
  - **Машину Podman не перезапускать и не перенастраивать:** `podman machine stop`, `start`, `set`, `rm`, `init` запрещены — это остановит чужие контейнеры. Если сборке в образе не хватает памяти машины (3,8 ГБ), используется путь с артефактом CI (задача 1).
- Тесты Valkey, как тесты PostgreSQL, без адреса падают с понятным текстом (`required_test_valkey_url()`), а не проходят молча; каждый тест пишет под своим случайным префиксом ключей. Изоляция выбрана по соединению: тесты не читают и не меняют состояние всего сервера (`INFO`, `CLIENT KILL TYPE`, `FLUSHDB`), а проверяют своё соединение через `CLIENT ID` и `CLIENT LIST ID`; поэтому они идут параллельно на одном контейнере.
- Этап 3Б не начинается, пока все три PR этапа 3 не слиты.
- **Входы WASM.** Задача, которая меняет вход сборки модулей (корневой `Cargo.toml`, `Cargo.toml` любого участника рабочего пространства, в том числе `apps/cloud-server/Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config*`, `packages/crypto-core-lib/build.rs`, любой `.rs` в `packages/crypto-core-lib/src`, `scripts/web-crypto-wasm.mjs`, `scripts/wasm-builder/*`), в том же коммите пересобирает оба модуля и коммитит их с манифестами: `bun run wasm:build` (образ) или, если образ недоступен, `bun run wasm:build:native`. Нативная сборка пишет в манифест `builder.platform: "native"`; `wasm:check` принимает обе платформы и сверяет хеши, поэтому промежуточные коммиты проходят. В main попадают только байты образа: это проверяет задание `wasm`, а перед push каждого PR модули пересобираются в образе или берутся из артефакта CI.
- Изменение поверхности FRB сопровождается `flutter_rust_bridge_codegen generate` (2.13.0) и закоммиченными сгенерированными файлами; `cargo test -p crypto-core-lib --features frb` проходит.
- На каждом коммите: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `bun run wasm:check` (ловит пропущенный вход WASM), затронутые тесты. Каждую команду запускать отдельно и смотреть код выхода.
- **Фильтры тестов.** `cargo test` принимает один позиционный фильтр; несколько передаются после `--` (`cargo test -p cloud-server -- wal metrics_endpoint`). Ошибка разбора команды или сборки не считается ожидаемым падением: в шаге 1 падает сам тест (утверждение или отсутствующий символ нового интерфейса), а исполнитель проверяет, что фильтры выбрали все названные тесты.
- Правки `deploy/ops/alerts.yml` и `deploy/cloud-server/compose.yaml` вшиваются в cloud-init с пределом размера: если `go test` падает на `TestEveryRoleCloudInitIsValidAndBelowProviderLimit` — остановиться с отчётом.
- Каждое принятое ограничение приватности, безопасности или сохранности — запись C в `docs/CAVEATS.md` по-русски (новые с C39; существующие записи дописываются, не удаляются). Каждая ручная проверка — строка по-английски в `docs/runbooks/owner-manual-checks.md`.
- Новый код начинается с падающего теста. Новые поля обмена получают тест круга MessagePack. «Expected: FAIL» относится к новым тестам; тесты с пометкой «(защитный)» уже зелёные и охраняют поведение.
- Коммиты заканчиваются строкой `Co-Authored-By:` с моделью, которая писала коммит.

Сокращения: `srv` — `apps/cloud-server/src`, `mig` — `apps/cloud-server/migrations`, `core` — `packages/crypto-core-lib/src`, `lbr` — `core/local_bridge_runner`, `desk` — `apps/kamori-desktop`, `web` — `apps/web-frontend/src`, `ws` — `web/lib/components/app/AppWorkspace.svelte`, `mob` — `apps/kamori-mobile/lib/src`, `acc` — `tests/acceptance`, `ci` — `.github/workflows/ci.yml`, `det` — `scripts/ci/detect-affected.sh` и его `.test.sh`.

## Сверка с кодом

Код прочитан на `09f8619`; ревью плана подтвердило каждую строку.

| Строка | Что в коде | Вывод |
|---|---|---|
| S1 | `append_operation` (`srv/features/operations/repositories.rs:243-263`) уже проверяет оба счётчика, пространства и аккаунта (замечание 2Б устарело). Снимки уже входят в расход: построчный триггер `adjust_operation_storage_usage` на каждую вставку в `operation_log`. Смена ключей лимит не проверяет. `rotate-key` вызывают только перед приглашением (`core/frb_api/invites.rs:264`, `ws:1934`), `/revoke` — удаление | Задача 9 |
| S2 | Подтверждено. `account_recovery_attempts` уже чистится (`srv/platform/maintenance.rs:62-78`). У `security_events` (IP и user-agent) нет читателей, кроме удаления аккаунта. Обнаружение повторного токена опирается на `replaced_by_token_id` предъявленной строки, FK — `ON DELETE SET NULL` | Задача 10 |
| S3 | `list_members` скрывает заблокированных (`spaces/repositories.rs:470-471`), а смена ключей требует пакет восстановления для каждого активного участника, включая заблокированного (`:775-798`) → 400. Телефон списка участников не показывает: `/members` читается только внутри смены ключей (`core/frb_api/invites.rs:184`), поэтому пометка для этапа 5 не нужна | Задачи 11 и 16 |
| S4, S5 | Готовность требует Valkey (`health/handlers.rs:28`); все пути идут через `ValkeyStore`, который открывает соединение на каждый вызов (`state_store.rs:117-248`). `/auth/refresh` — путь входа (`rate_limit.rs:128`): при сбое Valkey он получает 503, а токен доступа живёт 5 минут (`config.rs:367`). Тестов с настоящим Valkey нет | Задача 3 |
| S6 | Опрос `/auth/device-authorization/token` считается входом (`rate_limit.rs:120-133`), лимит входов в production — 30 в минуту на IP (`infra/main.go:179`), опрос — раз в 2 с: сам опрос исчерпывает лимит. `flow_id` лежит в теле MessagePack, поэтому лимит по попытке живёт в сервисе `token`. Desktop прекращает опрос на первой ошибке (`desk/src/lib/pages/LoginPage.svelte:220-237`) | Задачи 5 и 14 |
| S7 | На поток — запрос авторизации до транзакции (`spaces/services.rs:330-346`), выбор устройства и проверка подписи под блокировкой (`repositories.rs:804-825`), `UPDATE next_sequence` и `INSERT` (`:912-939`), плюс построчный триггер с двумя `UPDATE`: около шести операторов на поток | Задача 8a |
| Большие запросы | `request_guard` проверяет сеанс по заголовкам и резервирует слот (16) и байты (128 МиБ) по `Content-Length` до тела; `rotate_space_key` ещё раз вызывает `authorize_session` после чтения тела (`spaces/services.rs:223`), а токен доступа живёт 5 минут. Сроков чтения тела нет ни в сервере (`axum::serve` 0.8.9 без таймера hyper), ни в `deploy/edge/Caddyfile`. Тело читается в память целиком; у `cloud` нет предела памяти | Задача 8b |
| S8 | `axum::serve` без `with_graceful_shutdown` (`app/bootstrap.rs:51`); у `cloud` и `edge` в `deploy/cloud-server/compose.yaml` нет `stop_grace_period` (10 с) | Задача 6 |
| S9 | CORS навешан на подроутеры (`app/router.rs:149-161`), ограничитель, проверка запросов и метрики — снаружи: их ответы без CORS. 411 от `request_guard` метрики считают, 429 — нет. `Retry-After` не открыт браузеру | Задача 5 |
| S10 | `lock_read_access` берёт `FOR SHARE` (`operations/repositories.rs:375-423`) для чтения операций и устройств; `list_members` тоже; запрос устройств проходит всю `devices` с `OR EXISTS` | Задача 7 |
| S11 | Метрики архива WAL нет; pgBackRest пишет архив (`deploy/postgres/postgres-lib:144-146`), сердцебиение есть только у суточного бэкапа | Задача 4 |
| S12 | `verify_opaque_setup_fingerprint` вызывается только из `load_state` (`platform/state.rs:168-183`), а её никто не вызывает: `run()` строит `AppState::new` сам | Задача 6 |
| Прочее | Дубль `KAMORI_API_RATE_LIMIT_PER_MINUTE` в одном env-файле: `infra/main.go:146` (10000) и `:180` (1200) | Задача 5 |
| Перенос 2Б | `KAMORI_MAX_SNAPSHOT_BYTES` читается и проверяется (`platform/config.rs:473-482`), но ничего не ограничивает; отказ по роли или эпохе держит `FOR UPDATE` пространства (`operations/repositories.rs:170-233`); `authorize_principal_with_device_policy` (`common/authz.rs`) закрыта | Задачи 9 и 7 |
| D6 | `/auth/logout` без токена обновления ничего не отзывает (`auth/services/sessions.rs:128-167`); desktop `IssuedSession` знает только токен обновления | Задачи 11 и 14 |
| D9 | `mobile_discard_blocked_edit` передаёт `None` вместо показанного числа, Dart не передаёт `edit.dependents` (`mob/state/bridge_controller.dart:536-543`) | Задача 15 |
| W15 | CSP ставит SvelteKit только страницам (`web-frontend/vite.config.ts:17-33`); скрипт воркера `/_app/immutable/workers/…` отдаётся статикой adapter-node без заголовка | Задача 16 |
| W18 | CI собирает только clippy для wasm32 с clang из Ubuntu без версии; модули не пересобирает; проверки FRB нет; `packages/crypto-core-lib/*` не включает `mobile` в `det`. Образ web и выпуск берут закоммиченные модули (`wasm:check`), поэтому «результат CI попадает в выпуск» значит «в репозиторий». `podman machine inspect`: `Rosetta: true`, памяти 3,8 ГБ | Задачи 1 и 2 |
| Обмен | Сервер кодирует ответы картами (`with_struct_map`), ядро не использует `deny_unknown_fields`: новые поля `storage` и `suspended` старые клиенты пропускают | Поля без версии |
| W20 | В PR приёмка запускает только `@smoke`; из двух наборов там один тест; у `acc` нет `tsconfig.json` | Задача 2 |
| W27 | Подтверждено. `storedCloudBaseUrl` молча заменяет прежний адрес, и старый `scope` потом нечем вычислить | Задача 17 |
| D7, D8 | Помечены «3 (или 5)» и «3 (или 4)» | Решение владельца ниже |

## Итоги и решения

| Решение | Почему | Цена, если неверно |
|---|---|---|
| W18: образ `scripts/wasm-builder/Containerfile` из `rust:1.100.0-slim-bookworm`, закреплённого по digest (`podman pull`, затем `podman image inspect --format '{{.Digest}}'`); из архива LLVM 23.1.6 с SHA-256 в файле копируются только `clang`, `llvm-ar`, `wasm-ld` (если нужен) и `lib/clang/23`; `wasm-bindgen-cli 0.2.130` через `cargo install --locked`; Bun 1.4.5 — архив с SHA-256. Пакеты `apt-get` перечислены в `Containerfile`, не закреплены и только скачивают и распаковывают архивы: в байты они не входят | Каждый вход сборки закреплён; образ не публикуется, CI строит его из файла; кэш GHA не переполняется архивом LLVM | Сборка образа занимает минуты |
| Канонические байты — linux/amd64 (раннер GitHub). arm64 и macOS дают другие байты: триплет хоста входит в метаданные крейтов | Одна платформа без эмуляции в CI | На Mac сборка идёт через Rosetta |
| Если локальная сборка в образе невозможна (эмуляции нет или не хватает памяти): PR уходит с нативными байтами, задание `wasm` падает и выкладывает пересобранные файлы артефактом, они коммитятся в тот же PR. Артефакт берётся только из запуска на головном коммите PR; после коммита задание проверяет байты снова | Машину Podman перенастраивать нельзя | Лишний коммит в PR |
| Задание `wasm` запускается при изменении входов, `packages/*`, каталогов модулей и при `mark_all`; раз в неделю (`schedule`) образ строится без кэша и байты сравниваются | Иначе подменённый `.wasm` с пересчитанным манифестом проходит (C22), а дрейф `apt-get` не виден | Задание чаще |
| Проверка FRB — в задании `mobile-checks`; любая правка `packages/*` включает `mobile`; чистота — `git status --porcelain` (видит и новые файлы) | Типы из любого модуля ядра попадают в FRB | Задание телефона чаще |
| Valkey в тестах — `KAMORI_TEST_VALKEY_URL` без значения по умолчанию | `KAMORI_VALKEY_URL` по умолчанию — `127.0.0.1:6379`, тест мог бы писать в чужой Valkey | Ещё одна переменная в CI |
| Одно соединение — `redis::aio::ConnectionManager`, создаётся лениво; неудачное подключение запоминается на 2 с | Переподключается сам; сервер стартует без Valkey; при сбое запросы не ждут по 1 с каждый | Первый запрос после восстановления ждёт до 2 с |
| Готовность — только PostgreSQL; Valkey — метрика `kamori_valkey_up` и оповещение. При ошибке хранилища `/auth/refresh` пропускается, как обычные запросы; остальные пути входа отвечают 503 | Токен обновления — случайный секрет, подбор невозможен, повторное использование ловит PostgreSQL; без этого синхронизация остановилась бы через 5 минут | `/auth/refresh` и синхронизация без лимита на время сбоя (C51, принята владельцем 7 декабря 2026) |
| После переноса CORS наружу preflight-запросы не попадают в метрики | Их отвечает слой CORS до метрик | Нет |
| Остановка: готовность сразу 503, приём соединений прекращается, срок `KAMORI_SHUTDOWN_GRACE_SECONDS` = 20 с; у `cloud` и `edge` `stop_grace_period: 30s` | Один сервер без балансировщика (решение 2) | Запросы во время перезапуска повторяются клиентом |
| **Решение владельца 7 декабря 2026: проверка при допуске.** На больших маршрутах (`POST /operations`, загрузка объектов, `rotate-key`, `/revoke`) `request_guard` проверяет сеанс до тела, а истечение токена доступа во время отправки прощается: после чтения тела сервер перепроверяет в базе, что сеанс и устройство не отозваны, а аккаунт не заблокирован; членство и роль владельца проверяются в транзакции, как сейчас. Клиент обновляет токен прямо перед сменой. 25 МиБ остаются | Токен живёт 5 минут плюс 60 с допуска проверки JWT (`platform/jwt.rs:99`), а отправка 25 МиБ при 1 Мбит/с — около 4 минут плюс повторы | Запрос, допущенный со свежим токеном, принимается и после его истечения (C53) |
| Смены (`rotate-key`, `/revoke`): одна на сеанс одновременно и две на процесс (`KAMORI_MAX_CONCURRENT_ROTATIONS` = 2), внутри общего бюджета (16 слотов, 128 МиБ); сверх — 503 `server_busy`, `Retry-After: 5` | Медленные смены не останавливают записи всех: остаётся не меньше 14 слотов и 64 МиБ | Третья одновременная смена повторяется позже |
| Сроки тела: простой 30 с между частями (`TimeoutBody` tower-http 0.7.1) на всех маршрутах; общий (`DeadlineBody`) — 30 с для малых маршрутов и 90 с + `Content-Length` / 125 000 Б/с, не больше 660 с, для больших; сверх — 408 `request_timeout`, отсчёт после допуска. Caddy задаёт сроки на весь сервер: `read_header 10s`, `read_body 12m`, `idle 2m`, `write` не задаётся. Значения Caddy по умолчанию офлайн не проверены и считаются неизвестными, поэтому нужные заданы явно; `axum::serve` 0.8.9 таймера hyper не задаёт, срок заголовков держит только Caddy | Сейчас сроков нет (slowloris); один простой позволяет слать по байту раз в 29 с, один общий режет честную медленную отправку | Узел перед Caddy, обрывающий отправку раньше 11 минут, ломает большие смены (C52, этап 7) |
| Память: тело читается целиком, пик — около трёх размеров тела; худший случай при полном бюджете 128 МиБ — около 400 МБ. Это оценка только для больших тел: чтение (`GET /operations`, страница до 8 МиБ) по числу запросов не ограничено. Замер задачи 8a печатает пиковый RSS; у `cloud` в compose — `mem_limit`, **предварительно** `1g` (только файл, без развёртывания); окончательное число — удвоенный замер задачи 8a и память настоящего сервера в этапе 7 | Предел двух смен и бюджет ограничивают худший случай больших тел | Выход за предел убивает процесс и обрывает все текущие запросы; данные не теряются, транзакции откатываются (C54) |
| Сверка OPAQUE при запуске; при эфемерной настройке (только разработка) пропуск с предупреждением | Отпечаток эфемерной настройки меняется при каждом запуске | Нет |
| Мягкий предел = ⌊жёсткий × 9/10⌋, соблюдает ядро; расход приходит в ответах `POST /operations`, `GET /operations` и в списке пространств | Одно правило для трёх клиентов (решение 11) | Клиент со старым ядром пишет до жёсткого предела |
| **Решение владельца 7 декабря 2026 (C39 принята).** Участник видит числа пространства и только состояние аккаунта владельца (`ok`/`soft`/`hard`); числа аккаунта — только владельцу. Текст «Этапа 3» спецификации исправляется (задача 18) | Правки участника списываются с аккаунта владельца | Участник узнаёт, что аккаунт владельца почти полон |
| Смена ради приглашения (`rotate-key`) отклоняется 429 `quota_exceeded`, если расход вместе со снимками превысит мягкий предел; клиент проверяет предел до сборки снимков; `/revoke` не отклоняется никогда | Спецификация; отказ — до отправки мегабайтов | Расход после удаления участника может превысить 100 % (C41) |
| **Решение владельца 7 декабря 2026: таймаут смены ключей** = 90 с + размер тела / 125 000 Б/с (нижняя граница канала 1 Мбит/с), не больше 10 минут; после клиентского таймаута — один повтор, после 503 и обрыва соединения — до трёх; всего не больше трёх отправок тела, вся операция — не дольше 15 минут; 409 от `base_space_seq` — одна пересборка после синхронизации. Предел 25 МиБ остаётся; граница канала пишется в SPEC | Медленный канал не должен делать большую смену невозможной | Канал медленнее 1 Мбит/с не уложится |
| Сервер: бюджет смены на пределах — не больше 30 с (замер; запас до 90 с записывается); `lock_timeout` 5 с, `statement_timeout` 30 с, обработка 60 с (отсчёт после чтения тела); 55P03 и 57014 → 503 `server_busy` с `Retry-After: 5`. Повтор замера на настоящем сервере — в список этапа 7 | Повтор за первой попыткой получает повторяемый ответ | Замер на машине разработчика быстрее сервера |
| Точный повтор смены ключей отправляет **те же байты** | Новые снимки дают новые nonce, другой хеш запроса и 409 | Нет |
| Счётчики расхода — триггер на оператор (`REFERENCING NEW TABLE`); он срабатывает на каждой записи, поэтому замер охватывает и поток обычных записей. Инвариант «счётчик = сумма журнала» проверяется тестом; починка — команда `cloud-server storage recount [--space <id>]` | Иначе 10 000 снимков делают 20 000 `UPDATE`; завышенный счётчик блокирует и приглашения и сам не проходит | Починка ручная (C40) |
| Чтение — в транзакции `REPEATABLE READ, READ ONLY` без блокировок строк | Один снимок доступа и данных без ожидания записей | C48 |
| Отказ по роли или эпохе без блокировки, если операции с этим `client_op_id` нет | Перенос 2Б | C49 |
| Окна очистки: токены обновления — 30 дней после истечения и только если на них не ссылается через `replaced_by_token_id` строка, которая сама ещё в окне; сеансы операторов — 30 дней после истечения или отзыва; приглашения — 30 дней; `signup_completions` — 7 дней; резервирования выдачи — 35 дней; корзины выдачи: `quarter_hour` — 2 дня, `month` — 13 месяцев. Пакеты по 1000, до 10 пакетов на таблицу | Окна выбраны по читателям; потомок не удаляется раньше предка | C43 |
| **Решение владельца 7 декабря 2026:** `security_events` хранятся 90 дней (не 365) | Таблица хранит IP и user-agent, читателей нет | C44 |
| Опрос входа через браузер: 40 в минуту на `flow_id`, счёт — после того как попытка найдена и секрет совпал; сверх — 429 `rate_limited`, `Retry-After: 2`; лимит API на IP действует | S6; чужой `flow_id` не исчерпает лимит попытки, произвольный не создаёт ключей | C45 |
| Пометка «заблокирован» — только владельцу пространства, остальным `false` | Действовать по ней может только владелец | Нет |
| Desktop: 429, 5xx, отказ сети и таймаут опроса → `retry`; попытка не заканчивается до срока | Тестируется с имитацией сервера | Нет |
| W27: прежний адрес API хранится (до 5), ведущая вкладка ставит отметку `kamori-web-engine:unsent:<scope>` = `{origin}`; при входе web называет сервер, под которым правки остались; отметка снимается при удалении аккаунта. Правки не переносятся и не удаляются | Другой адрес может быть другим сервером; W11 меняет `scope` в этапе 4 | C46 |
| W15: две политики. Воркеры движка: `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' <API>`; `/service-worker.js` — политика страницы. Сборка пишет `build/worker-csp.json`, `scripts/frontend-server.mjs` ставит заголовки | Воркер держит ключи и ходит только в API; service worker пересылает запросы страницы | Нет |
| **Решение владельца 7 декабря 2026:** D7 переходит в этап 5, D8 — в этап 4, подплан 5; оба вписываются в текст этих этапов спецификации | D7 — desktop; D8 зависит от идентичности устройств нового протокола | Нет |

Решения, принятые по ходу выполнения, дописываются в «Итоги выполнения» в конце.

## Покрытие «Этапа 3»

| Пункт спецификации | Задача | Главный тест | Где |
|---|---|---|---|
| Лимит журнала, два предела, расход | 9, 12 | `append_reports_usage_and_both_limits`, `a_create_over_the_soft_limit_is_refused` | PG; ядро |
| Смена ключей и лимит, пределы 10 000 / 25 МиБ | 8a, 9, 13 | `an_invite_rotation_over_the_soft_limit_is_refused`, `rotation_at_the_limits_fits_the_client_timeout` | PG |
| Удаление не освобождает место (SPEC §10) | 18 | — (документ) | — |
| Заблокированный участник | 11, 16 | `the_owner_can_remove_a_suspended_member` | PG |
| Доступность и Valkey | 3 | `readiness_ignores_valkey`, `refresh_works_while_valkey_is_down` | PG, Valkey |
| Вход через браузер | 5, 14 | `browser_sign_in_polls_are_limited_per_attempt_not_per_ip` | Valkey |
| Ошибки: CORS, `Retry-After`, метрики | 5 | `a_rate_limited_answer_carries_cors_and_exposes_retry_after` | Valkey |
| Остановка | 6 | `shutdown_waits_for_a_request_in_flight` | PG |
| Очистка | 10 | `each_growing_table_is_cleaned_after_its_window` | PG |
| Смена ключей: пакеты, подписи, таймауты, повтор, допуск | 8a, 8b, 13 | `a_rotation_updates_the_space_and_account_rows_a_fixed_number_of_times` | PG |
| Чтение без блокировок | 7 | `a_read_does_not_wait_for_a_locked_space` | PG |
| OPAQUE, WAL, дубль переменной | 6, 4, 5 | `prepare_refuses_a_mismatched_opaque_setup`, `metrics_report_the_wal_archiver` | PG |

Критерий «смена на пределах укладывается в таймаут вместе с передачей» выполняется построением: таймаут растёт с телом из расчёта 1 Мбит/с и оставляет серверу 90 с, замер задачи 8a требует не больше 30 с, сроки чтения тела сервера и Caddy не короче клиентского, а токен проверяется при допуске (задача 8b). Узлы перед Caddy проверяются в этапе 7 (C52).

## Review Focus

Порядок — по важности из ревью Fable.

1. **Пакетная смена и триггер расхода на оператор.** Триггер срабатывает на каждой записи: ошибка портит расход у всех. Ожидание: счётчик равен сумме журнала после записей, смен и удалений; одна новая эпоха при повторе. (Задача 8a.)
2. **Бюджет больших запросов и срок токена.** Ожидание: медленные смены не делают `POST /operations` 503; токен, истёкший во время отправки, не мешает; отзыв сеанса или устройства и смена членства во время отправки — отказ. (Задача 8b.)
3. **Очистка токенов одновременно с заменой и предъявлением старого.** Ожидание: токен в окне и его потомки не удаляются, повтор старого токена отзывает все сеансы. (Задача 10.)
4. **W18 — цепочка поставки.** Ожидание: подменённый модуль или вход сборки не проходит задание `wasm`. (Задачи 1 и 2.)
5. **Счётчик мягкого предела.** Ожидание: на пределе удаление принимается, создание, правка и приглашение отклоняются до записи и отправки; завышенный счётчик чинится командой. (Задачи 8a, 9, 12, 13.)
6. **Valkey перезапускается.** Ожидание: готовность 200, вход 503, `/auth/refresh` и синхронизация работают, переподключение само. (Задача 3.)
7. **CSP воркеров.** Ожидание: движок работает под рабочей политикой в Chromium, Firefox и WebKit. (Задача 16.)
8. **Таймауты, 503 и 409.** Ожидание: повтор за идущей сменой — `server_busy`, не 500; 409 от параллельной записи — одна пересборка; вся операция не дольше 15 минут; SIGTERM во время смены — всё или ничего. (Задачи 6, 8a, 8b, 13.)
9. **Не из списка контроллера:** чтение и отказ без блокировок (C48, C49) и перестановка CORS — ошибка ломает всех браузерных клиентов. (Задачи 5 и 7.)

---

### Task 1: W18 — модули WASM в закреплённом образе

**Files:**
- Create: `scripts/wasm-builder/Containerfile`
- Modify: `scripts/web-crypto-wasm.mjs`, `scripts/web-crypto-wasm.test.mjs`, корневой `package.json` (`wasm:build`, `wasm:build:native`), `ci` (задание `wasm`, `required`, `schedule`), `det`, `AGENTS.md` (Web WASM modules), `docs/CAVEATS.md` (C22), оба `manifest.json` и модули

**Interfaces:**
- Produces: рецепт манифеста получает `builder: {containerfile: <sha256 файла>, platform: "linux/amd64" | "native"}`; `wasm:check` принимает обе платформы, сверяет хеши и падает, если `Containerfile` изменён без пересборки. `bun run wasm:build` — сборка в образе (`podman`, иначе `docker`; `--platform linux/amd64`; репозиторий в `/kamori`, `CARGO_HOME=/cargo`, отдельный том `CARGO_TARGET_DIR`, чтобы не делить `target/` с хостом). `bun run wasm:build:native` — прежняя сборка на хосте. Выход `det`: `wasm=true` для входов из Global Constraints, `packages/*`, `scripts/wasm-builder/*`, `apps/web-frontend/src/lib/wasm/*` и в `mark_all`.
- `Containerfile`: `RUSTUP_TOOLCHAIN=1.100.0` и `rustup target add wasm32-unknown-unknown` (иначе `rust-toolchain.toml` при каждом запуске качает цели Android и iOS и `rust-src`); из архива LLVM копируется файл `clang-23`, а не ссылка `clang`. `det` также ставит `wasm=true` для `.cargo/config`, `.cargo/config.toml` и `packages/crypto-core-lib/build.rs`; все ожидаемые блоки `detect-affected.test.sh` получают строки `wasm=` и `web_engine=`, задание `changes` — новые `outputs`.
- Задание CI `wasm`: строит образ (buildx и кэш, действия закреплены по SHA), собирает оба модуля, затем `git status --porcelain -- apps/web-frontend/src/lib/wasm` должен быть пуст; иначе выкладывает каталог артефактом `wasm-modules-${{ github.event.pull_request.head.sha || github.sha }}` (на `pull_request` `github.sha` — коммит слияния) и падает. Входит в `required`. По `schedule` раз в неделю — сборка образа без кэша и то же сравнение.

- [ ] **Step 0: Проверки до работы** — (а) `podman run --rm --platform linux/amd64 docker.io/library/rust:1.100.0-slim-bookworm uname -m` → `x86_64`, иначе путь с артефактом; (б) архив `LLVM-23.1.6-Linux-X64.tar.xz` существует в выпусках LLVM и его SHA-256 совпадает с опубликованной; если архива нет — ближайший доступный выпуск 23.x, и закрепление clang меняется в обоих местах (`Containerfile` и `engineClang` в `scripts/web-crypto-wasm.mjs`) с записью в отчёт.

- [ ] **Step 1: Тесты** — `web-crypto-wasm.test.mjs`: `the recipe names the builder image and platform`, `a changed Containerfile fails the check`, `a native build passes the local check`; `detect-affected.test.sh`: `apps/web-frontend/src/lib/wasm/kamori-engine/kamori_engine_bg.wasm` → `wasm=true`; `apps/cloud-server/Cargo.toml` → `wasm=true`; `packages/kamori-pim/src/lib.rs` → `wasm=true`; `apps/cloud-server/src/main.rs` → `wasm=false`; `mark_all` → `wasm=true`; `packages/crypto-core-lib/build.rs` → `wasm=true`.

Run: `node --test scripts/web-crypto-wasm.test.mjs`; `bash scripts/ci/detect-affected.test.sh`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces. Digest и SHA-256 записать процедурой из «Итогов». В образе `clang --version` даёт 23.1.6 (скрипт проверяет).
- [ ] **Step 3: Воспроизводимость** — собрать в образе дважды: из рабочего дерева и из `git worktree` в другом каталоге. Run: `bun run wasm:build` в обоих; `cmp` обоих `.wasm`; `bun run wasm:check`. Expected: байты совпадают, PASS. Нехватка памяти — путь с артефактом, записать в отчёт.

- [ ] **Step 4: Документы и коммит** — `AGENTS.md`: сборка в образе, канонические байты linux/amd64, нативная сборка только для промежуточных коммитов, путь с артефактом. C22 дописать: «Пересмотр (этап 3): CI пересобирает модули в закреплённом образе и сравнивает байты; подмена с пересчитанным манифестом не проходит. Остаются правка workflow или `det` в том же PR и подмена закреплённых входов вместе с контрольной суммой — оба видны в ревью».

`git commit -m "build: build both WASM modules in a pinned linux/amd64 image and check them in CI"`

- [ ] **Step 5: Критерий W18 (после «да» владельца на push PR 1)** — задание `wasm` зелёное на PR; повторный запуск задания даёт те же байты. Без этого этап 3Б не начинается.

---

### Task 2: Проверка FRB в CI и наборы web в PR (W18, W20)

**Files:**
- Create: `acc/tsconfig.json`
- Modify: `ci` (`mobile-checks`, `frontend`, `server-image`), `det`, `acc/package.json` (`web`, `check`, `typescript`), `scripts/acceptance.sh` (набор `web`), файлы `acc` с ошибками типов, при расхождении — `core/frb_generated.rs` и `mob/rust/gen/*`

**Interfaces:**
- Produces: в `mobile-checks` — Rust 1.100.0, `cargo install flutter_rust_bridge_codegen --version 2.13.0 --locked`, `flutter_rust_bridge_codegen generate` из корня, затем `git status --porcelain -- packages/crypto-core-lib/src apps/kamori-mobile/lib/src/rust/gen` пуст. Генератор не должен ставить незакреплённый `cargo-expand`: если ставит, закрепить версию в шаге. `acc/package.json`: `typescript` той же версии, что у `apps/web-frontend`. `det`: `packages/*` и `flutter_rust_bridge.yaml` → `mobile=true`; выход `web_engine=true` для `apps/web-frontend/*`, `packages/*`, `Cargo.lock`, `acc/specs/web-sync.spec.ts`, `acc/specs/browser-durability.spec.ts`, `acc/support/*`, `acc/fixtures/browserDurability*`. `acc/package.json`: `"web": "playwright test specs/web-sync.spec.ts specs/browser-durability.spec.ts"`, `"check": "tsc --noEmit -p tsconfig.json"`. В `server-image` для PR после smoke — `bash scripts/acceptance.sh web` при `web_engine`; условия шагов логов и артефактов при сбое включают этот шаг. Задание `server-image` идёт только при `server == 'true'`, поэтому будущие `packages/*` покроет этап 3Б (записать). В `frontend` — `bun run --cwd tests/acceptance check`.

- [ ] **Step 0: Поведение генератора FRB** — до проверки дрейфа запустить `flutter_rust_bridge_codegen generate` 2.13.0 на чистом дереве и записать в отчёт: меняет ли он файлы, какие пути пишет, ставит ли `cargo-expand` или другие инструменты, нужна ли сеть. Проверку дрейфа писать по этому факту.

- [ ] **Step 1: Тесты** — `detect-affected.test.sh`: `apps/web-frontend/src/lib/engine/client.ts` → `web_engine=true`; `apps/cloud-server/src/main.rs` → `web_engine=false`; `packages/crypto-core-lib/src/frb_api/invites.rs` → `mobile=true`.

Run: `bash scripts/ci/detect-affected.test.sh`; `bun run --cwd tests/acceptance check`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces. Сначала локально `flutter_rust_bridge_codegen generate`: если файлы меняются, закоммитить их здесь. Ошибок типов `acc` больше 30 — остановиться с отчётом.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; генерация FRB и `git status --porcelain`; `bun run acceptance:smoke`; `bash scripts/acceptance.sh web`. Expected: PASS.

`git commit -m "ci: check generated FRB files and run the web sync suites on pull requests"`

- [ ] **Step 4: Байты образа перед push PR 1** — пересобрать модули в образе (или взять артефакт) и закоммитить при расхождении; `bun run wasm:check`.

---

### Task 3: Valkey — одно соединение, готовность без Valkey, обновление токена при сбое (S4, S5)

**Files:**
- Modify: `apps/cloud-server/Cargo.toml` (`redis` + `connection-manager`), `srv/platform/state_store.rs`, `srv/platform/test_support.rs`, `srv/platform/rate_limit.rs`, `srv/features/health/handlers.rs`, `deploy/ops/alerts.yml`, `infra/cloud_init_test.go`, `ci` (служба `valkey` в задании `rust`, `KAMORI_TEST_VALKEY_URL`), `turbo.json` (`KAMORI_TEST_VALKEY_URL` в `passThroughEnv` у `cloud-server#test`), `AGENTS.md` (переменная и команда контейнера Valkey), `apps/cloud-server/README.md`, модули WASM (вход изменён)

**Interfaces:**
- Produces:
  - `ValkeyStore` хранит `client` и `OnceCell<ConnectionManager>`; `async fn connection(&self) -> Result<ConnectionManager, StateStoreError>`; неудачное подключение запоминается на 2 с, в это время обращения сразу получают ошибку. `ConnectionManagerConfig`: таймаут соединения 1 с, ответа 500 мс.
  - В `StateStore`: `async fn ping(&self)`; `async fn increment_many(&self, keys: &[(&str, u64)], ttl: Duration) -> Result<Vec<u64>, StateStoreError>` — один `EVAL`, TTL только новым ключам; `InMemoryStore` — то же атомарно. `rate_limit::enforce` считает оба счётчика одним вызовом; при ошибке хранилища `/auth/refresh` пропускается дальше, остальные пути входа — 503.
  - `test_support::required_test_valkey_url() -> String` (`KAMORI_TEST_VALKEY_URL`, пустое = нет; паника с текстом про отдельный Valkey), `test_valkey_store() -> ValkeyStore` с префиксом `kamori:test:<uuid>:`.
  - `ready`: только `SELECT 1` с таймаутом 2 с. Метрика `kamori_valkey_up` (0/1, `ping` с таймаутом 1 с); оповещение `KamoriValkeyUnavailable` (`max(kamori_valkey_up) == 0`, `for: 2m`, critical).

- [ ] **Step 1: Тесты**

- Valkey: `valkey_store_reuses_one_connection` (100 операций, `CLIENT ID` у всех один), `valkey_store_reconnects_after_the_connection_is_killed` (`CLIENT KILL ID <id>`, где id получен `CLIENT ID` через то же соединение; не позже третьей попытки проходит), `increment_many_counts_both_keys_in_one_script` (`TTL` ≤ 60; `tot-cmds` своего соединения из `CLIENT LIST ID <id>` вырос на 1, не считая самой проверки; если поля нет — счёт вызовов обёрткой над соединением).
- PG: `readiness_ignores_valkey` (хранилище на `valkey://127.0.0.1:1/0` → 200, `kamori_valkey_up 0`), `readiness_is_unavailable_without_postgres` (защитный), `refresh_works_while_valkey_is_down` (Valkey `127.0.0.1:1`: `/auth/refresh` выдаёт новую пару, `/auth/signin/start` — 503).
- PG + молчащий Valkey: `a_hanging_valkey_does_not_stall_requests` (локальный `TcpListener` принимает и молчит; общий контейнер не останавливать; `GET /operations` отвечает меньше чем за 2 с, `/auth/signin/start` — 503), `a_failed_connection_is_remembered_briefly` (10 запросов подряд к `127.0.0.1:1` — одна попытка подключения).
- Unit: `in_memory_increment_many_matches_the_contract`. Go: `TestValkeyAlertExists`.

Run: с переменными из Global Constraints `cargo test -p cloud-server -- valkey increment_many readiness failed_connection`; `cd infra && go test ./...`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run wasm:build`; `bun run wasm:check`; `bun run test --filter=cloud-server` с обеими переменными. Expected: PASS.

`git commit -m "cloud-server: share one Valkey connection, keep readiness on PostgreSQL and let refresh through a Valkey outage"`

---

### Task 4: Метрики и оповещения архива WAL (S11)

**Files:**
- Modify: `srv/features/health/handlers.rs`, `deploy/ops/alerts.yml`, `infra/cloud_init_test.go`

**Interfaces:**
- Produces: `kamori_postgres_wal_archive_last_success_timestamp_seconds`, `…_last_failure_timestamp_seconds`, `kamori_postgres_wal_archive_pending_segments` (из `pg_stat_archiver` и `pg_walfile_name(pg_current_wal_lsn())`), без меток. Чистые `wal_segment_number(name: &str) -> Option<u64>` (`log × 256 + seg`) и `pending_wal_segments(current: &str, last_archived: Option<&str>) -> u64` = номер текущего − номер последнего архивного − 1, не меньше 0; без архивации или если `last_archived_wal` — имя `.history` или `.backup` — 0. Оповещения `KamoriWalArchiveFailing` (сбой позже успеха, `for: 10m`, critical), `KamoriWalArchiveLagging` (`> 3`, `for: 15m`, warning).

- [ ] **Step 1: Тесты** — PG: `metrics_report_the_wal_archiver` (строки есть; без архивации `pending_segments 0`); `metrics_endpoint_has_no_dynamic_labels` читает ответ обработчика `/metrics` (имеющийся `platform/metrics.rs::output_has_no_dynamic_labels` проверяет только `HttpMetrics::render`) и покрывает новые строки и `kamori_valkey_up`. Unit: `pending_wal_segments_counts_across_a_log_boundary` (`000000010000000100000002` после `0000000100000000000000FF` → 2), `pending_wal_segments_ignores_history_and_backup_names`. Go: `TestWalArchiveAlertsExist`.

Run: `cargo test -p cloud-server -- wal metrics_endpoint`; `cd infra && go test ./...`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1. Expected: PASS.

`git commit -m "cloud-server: report the WAL archiver and alert when it fails or lags"`

---

### Task 5: Ограничитель запросов — CORS, метрики отклонённых, опрос входа по попытке (S6 сервер, S9, дубль переменной)

**Files:**
- Modify: `srv/app/router.rs`, `srv/platform/rate_limit.rs`, `srv/features/auth/services/device_authorization.rs`, `infra/main.go` (удалить строку 146), `infra/*_test.go`

**Interfaces:**
- Consumes: `increment_many`, `test_valkey_store` (задача 3).
- Produces:
  - Порядок снаружи внутрь: `TraceLayer` → `ScopedCorsLayer` → `metrics::record_http` → `rate_limit::enforce` → `request_guard::enforce` → маршруты. `ScopedCorsLayer { consumer: CorsLayer, admin: CorsLayer }` выбирает политику операторов для путей на `/admin-api/`; CORS подроутеров убирается. `build_cors_layer` добавляет `expose_headers([RETRY_AFTER])`.
  - `is_credential_endpoint("/auth/device-authorization/token") == false`; `device_authorization::token` считает `rate:device-flow:<flow_id>` (60 с) **после** того, как попытка найдена и секрет совпал; больше `DEVICE_FLOW_POLLS_PER_MINUTE = 40` → 429 `rate_limited`, `Retry-After: 2`. Неверный секрет остаётся под лимитом API на IP.
  - Env production: `KAMORI_API_RATE_LIMIT_PER_MINUTE=1200` один раз.

- [ ] **Step 1: Тесты** (Valkey; PG там, где нужен сеанс)

- `a_rate_limited_answer_carries_cors_and_exposes_retry_after` (лимит API 1; второй — 429 с `access-control-allow-origin` и `retry-after` в `access-control-expose-headers`).
- `a_request_guard_refusal_carries_cors` (PG + Valkey: `request_guard` сначала проверяет сеанс; `POST /operations` без `Content-Length` → 411 с CORS).
- `rejected_requests_are_counted` (`kamori_http_responses_4xx_total` включает 429; счёт 411 — защитный).
- `admin_origin_gets_no_consumer_cors_on_rejection` (новый, зелёный сразу); `consumer_and_admin_origins_are_not_interchangeable` зелёный.
- `browser_sign_in_polls_are_limited_per_attempt_not_per_ip` (лимит входов 30: 40 опросов попытки A с одного IP — `pending`, 41-й — 429 с `Retry-After: 2`; попытка B и `/auth/signin/start` с того же IP не отклонены).
- `polls_with_a_wrong_secret_do_not_use_the_attempt_budget` (50 опросов с неверным секретом, затем опрос с верным — `pending`; ключа попытки для неизвестного `flow_id` в Valkey нет).
- Go: `TestApiRateLimitIsSetOnce` (одна строка, 1200).

Run: `cargo test -p cloud-server -- cors rejected polls origins`; `cd infra && go test ./...`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run acceptance:smoke`. Expected: PASS.

`git commit -m "cloud-server: answer rate-limited and guarded requests with CORS and limit sign-in polls per attempt"`

---

### Task 6: Корректная остановка и сверка OPAQUE (S8, S12)

**Files:**
- Modify: `srv/app/bootstrap.rs`, `srv/platform/{state,config,maintenance,test_support}.rs`, `srv/features/health/handlers.rs`, `apps/cloud-server/Cargo.toml` (`tokio` + `signal`: в дереве `cloud-server` его нет), `deploy/cloud-server/compose.yaml`, `infra/cloud_init_test.go`, `apps/cloud-server/README.md`, модули WASM (вход изменён)

**Interfaces:**
- Produces:
  - `AppState.lifecycle: Arc<Lifecycle>`; `Lifecycle::begin_shutdown(&self)`, `is_shutting_down(&self) -> bool`, `shutdown_requested(&self) -> impl Future<Output = ()>`. `ready` отвечает 503 `{"status":"draining"}` после `begin_shutdown`. Цикл обслуживания выходит по `shutdown_requested`.
  - `pub async fn prepare(config: Config) -> anyhow::Result<AppState>` — пул, Valkey, состояние, `verify_opaque_setup_fingerprint` (эфемерная настройка — пропуск с `warn!`); `load_state` удаляется.
  - `pub async fn serve(listener: TcpListener, state: AppState, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()>`: по сигналу `begin_shutdown`, `with_graceful_shutdown`; через `shutdown_grace_seconds` возвращается. `run()` = `prepare` → bind → `serve(…, SIGTERM | Ctrl-C)`.
  - Config: `KAMORI_SHUTDOWN_GRACE_SECONDS`, по умолчанию 20, допустимо 1–120. Compose: `stop_grace_period: 30s` у `cloud` и `edge`.

- [ ] **Step 1: Тесты** (PG)

- `readiness_is_unavailable_while_draining`.
- `shutdown_waits_for_a_request_in_flight` (запись ждёт блокировку пространства, которую держит тест; сигнал; блокировка отпускается через 200 мс; ответ 200; `serve` завершился).
- `shutdown_gives_up_after_the_grace_period` (срок 1 с; `serve` возвращается меньше чем за 1,5 с).
- `shutdown_during_a_rotation_commits_or_rolls_back_whole` (эпоха и число снимков — либо обе прежние, либо обе новые; точный повтор проходит).
- `prepare_records_the_first_opaque_fingerprint`, `prepare_refuses_a_mismatched_opaque_setup` — в своей схеме (как `admission_database()` в `lock_regressions.rs`); постоянная настройка пишется `opaque-setup generate` во временный файл: с эфемерной сверка пропускается, и тест прошёл бы впустую.
- `prepare_skips_the_check_for_an_ephemeral_setup`, `shutdown_grace_must_be_between_1_and_120`. Go (`infra/cloud_init_test.go`): `TestCloudAndEdgeHaveAStopGracePeriod`.

Run: `cargo test -p cloud-server -- draining shutdown prepare_`; `cd infra && go test ./...`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run wasm:build`; `bun run wasm:check`. Expected: PASS.

`git commit -m "cloud-server: drain in-flight requests on SIGTERM and check the OPAQUE setup at startup"`

---

### Task 7: Чтение без блокировок, запрос устройств по индексам, отказ без блокировки (S10, перенос 2Б)

**Files:**
- Modify: `srv/features/operations/{repositories,services}.rs`, `srv/features/spaces/repositories.rs`, `srv/features/operations/lock_regressions.rs`

**Interfaces:**
- Produces:
  - `begin_read_snapshot(pool) -> sqlx::Transaction` (`REPEATABLE READ, READ ONLY`); `read_access(tx, user_id, space_id) -> anyhow::Result<Result<i64, SpaceRefusal>>` заменяет `lock_read_access` (тот же порядок отказов, без `FOR SHARE`). Так читают `list_operations`, `list_space_devices`, `list_members`.
  - Устройства: `UNION` авторов операций после `history_start_seq` (индекс `idx_operation_log_space_device_seq`) и активных устройств активных участников (`idx_devices_user_active`).
  - `load_append_signing_key` возвращает `AppendPrecheck { signing_public_key, can_write, current_key_epoch }`. При `!can_write` или чужой эпохе и отсутствии строки с этим `client_op_id` (`operation_exists`, без блокировки) — отказ `ReadOnly`/`StaleEpoch` сразу; иначе прежний путь под блокировками.

- [ ] **Step 1: Тесты** (PG)

- `a_read_does_not_wait_for_a_locked_space`, `a_devices_read_does_not_wait_for_a_locked_space` (другое соединение держит `FOR UPDATE`; ответ меньше чем за 1 с).
- `devices_query_uses_indexes` — в своей схеме с реалистичным объёмом (20 000 устройств у 2 000 пользователей, 50 000 операций в других пространствах), затем `ANALYZE`; без `enable_seqscan = off` каждый узел по `devices` и `operation_log` в `EXPLAIN (FORMAT JSON)` имеет `Index Cond`, использованы `idx_operation_log_space_device_seq` и `idx_devices_user_active`.
- `a_reader_write_is_refused_without_locking_the_space`, `a_stale_epoch_write_is_refused_without_locking_the_space`; `an_exact_retry_after_demotion_still_answers_the_first_seq` (защитный).
- `former_member_read_waits_for_the_space_without_holding_the_member_row` переписывается в `former_member_read_does_not_wait_for_a_locked_space` (`MembershipEnded` меньше чем за 1 с; повторное вступление под блокировкой проходит).

Run: `cargo test -p cloud-server -- locked_space devices_query without_locking exact_retry_after_demotion`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; весь `cargo test -p cloud-server`. Expected: PASS.

`git commit -m "cloud-server: read operations, devices and members without row locks"`

---

### Task 8a: Смена ключей — пакеты, подписи вне блокировок, триггер, пересчёт, замеры (S7)

**Files:**
- Create: `mig/202612070001_statement_level_usage_triggers.sql`, `srv/features/spaces/rotation_bench.rs`
- Modify: `srv/features/spaces/{services,repositories}.rs`, `srv/features/common/errors.rs`, `srv/main.rs` (`storage recount`), `apps/cloud-server/Cargo.toml` (`libc` в `[dev-dependencies]` для `getrusage`), `apps/cloud-server/README.md`, модули WASM (вход изменён)

**Interfaces:**
- Produces:
  - Миграция: `operation_storage_usage_insert/delete` заменяются триггерами на оператор (`REFERENCING NEW TABLE AS inserted` / `OLD TABLE AS removed`); каскадное удаление пространства освобождает расход один раз.
  - `recount_storage_usage(pool, space_id: Option<Uuid>)` и команда `cloud-server storage recount [--space <id>]`: по одному пространству в своей транзакции с порядком блокировок записи (пространство `FOR UPDATE`, затем владелец), счётчик пространства = сумма его журнала, счётчик аккаунта = сумма его пространств.
  - `load_rotation_signers(pool, actor_id, space_id, device_ids: &[Uuid]) -> anyhow::Result<HashMap<Uuid, Vec<u8>>>` — один запрос; `verify_rotation_snapshots(snapshots, &signers) -> Result<(), ApiError>` — в `spawn_blocking`, до транзакции.
  - `MemberRotation.signers: &HashMap<Uuid, Vec<u8>>`. В транзакции: `SET LOCAL lock_timeout = '5s'`, `SET LOCAL statement_timeout = '30s'`; авторы перепроверяются одним `SELECT … WHERE id = ANY($1) … FOR SHARE`, ключи совпадают с проверенными; пакеты и снимки — по одному `INSERT … SELECT FROM unnest(…)`; `next_sequence` растёт одним `UPDATE … RETURNING`, снимки по `stream_id` получают `space_seq = start + ordinality`.
  - SQLSTATE `55P03` и `57014` → 503 `server_busy`, `Retry-After: 5`; обработка ограничена 60 с (`tokio::time::timeout` вокруг работы после извлечения тела, не вокруг чтения) → тот же ответ.
  - `ROTATION_SNAPSHOT_MAX_COUNT = 10_000`, `ROTATION_SNAPSHOT_MAX_BYTES = 25 MiB` без изменений, если замер укладывается.

- [ ] **Step 1: Тесты** (PG)

- `a_rotation_updates_the_space_and_account_rows_a_fixed_number_of_times` — в своей схеме, пул на одно соединение; смена с 500 снимками; затем `SELECT pg_stat_force_next_flush()` и в читающем соединении `SELECT pg_stat_clear_snapshot()`; прирост `n_tup_upd` у `security_spaces` и `users` не больше 4 каждый.
- `a_rotation_charges_its_snapshots_exactly` (защитный), `a_space_purge_releases_usage_once` (защитный); `readiness_sixteen_workers_preserve_exact_usage_and_sequences` зелёный.
- `a_snapshot_from_a_device_revoked_after_verification_is_refused` (защитный; ничего не записано).
- `a_retry_behind_a_running_rotation_is_busy_not_internal` (первая смена держит блокировку дольше 5 с; повтор с тем же `rotation_id` — 503 `server_busy`; после фиксации — успех с той же эпохой). Тест ограничен своим `tokio::time::timeout(10 s)`: до исправления он висит, а не падает.
- `usage_counters_equal_the_real_sum` (защитный; после записей, смен, удаления пространства счётчики равны сумме по журналу), `recount_fixes_a_drifted_counter`, `recount_beside_concurrent_appends_is_exact` (16 потоков записи и пересчёт одновременно; после — счётчики равны сумме).
- `#[ignore] append_throughput_with_the_statement_trigger` — 10 000 записей одним и 16 потоками; записи в секунду до и после изменения — в отчёт; падение больше 10 % — остановиться с отчётом.
- `#[ignore] rotation_at_the_limits_fits_the_client_timeout` — через роутер (`oneshot`, MessagePack): 10 000 потоков × 2 621 байт и 1 поток × 25 МиБ; печатает время, размер тела, пиковый RSS (`getrusage`) и запас до 30 с и до 90 с. Тело около 29 МБ при пределе маршрута 32 МиБ: ответ 400 `invalid_request` (`MsgPack` сейчас так отвечает на превышение размера; 413 — после задачи 8b) — результат о размере; тогда предел снимков снижается.

Run: `cargo test -p cloud-server -- rotation usage recount snapshot_from sixteen_workers`; `cargo test -p cloud-server --release -- --ignored --nocapture append_throughput rotation_at_the_limits`. Expected: FAIL (замеры до изменения — в отчёт).

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Замер и предел** — три запуска каждого замера, медиана, запас и пиковый RSS в отчёт и в «Итоги выполнения». Больше 30 с — пропорционально уменьшить оба предела и записать новые числа для SPEC (задача 18). Run: замеры; все тесты шага 1; `bun run wasm:build`; `bun run wasm:check`. Expected: PASS, медиана не больше 30 с.

`git commit -m "cloud-server: rotate space keys with batched statements and signatures checked outside locks"`

---

### Task 8b: Большие запросы — допуск, сроки тела, бюджет смен, Caddy, память

**Files:**
- Modify: `srv/platform/{request_guard,config,state,test_support}.rs`, `srv/features/common/{authz,msgpack,errors}.rs`, `srv/features/{spaces,operations,cas}/{handlers,services}.rs` (`authorize_session` вызывается в сервисах: `spaces/services.rs:223`, `operations/services.rs:27`, `cas/services.rs:47`), `apps/cloud-server/Cargo.toml` (`tower-http` + `timeout`), `deploy/edge/Caddyfile`, `deploy/cloud-server/compose.yaml`, `infra/cloud_init_test.go`, `apps/cloud-server/README.md`, модули WASM (вход изменён)

**Interfaces:**
- Consumes: пиковый RSS замера задачи 8a.
- Produces:
  - Допуск: `request_guard` на больших маршрутах вызывает `authorize_principal` и кладёт в расширения запроса `AdmittedSession { user_id, session_id, device_id }`; `device_id` — `refresh_tokens.device_id` строки `session_id`: запрос `authorize_principal_with_device_policy` возвращает его дополнительно. `authorize_admitted(state, &AdmittedSession) -> Result<Uuid, ApiError>` проверяет в базе строку сеанса (не отозвана, `expires_at > now()`), устройство и блокировку аккаунта, но не срок токена доступа; при `account_state_checks_enabled == false` возвращает `user_id` без запроса, как `authorize_principal`. Сервисы четырёх больших маршрутов вызывают её вместо `authorize_session`; без `AdmittedSession` в расширениях обработчик отвечает 401, а не пропускает. Новые поля `Config` дописываются в литерал `test_support.rs`.
  - Бюджет смен: `AppState.rotation_semaphore` (`KAMORI_MAX_CONCURRENT_ROTATIONS`, 2) и `active_rotation_sessions: Mutex<HashSet<Uuid>>`, берутся в `request_guard` до байтов; сверх — 503 `server_busy`. Запись сеанса снимается охранным объектом при любом завершении запроса, включая обрыв.
  - Сроки тела: `BodyTimeouts { idle: 30 s, small_total: 30 s, max_total: 660 s }` (`KAMORI_BODY_IDLE_TIMEOUT_SECONDS`, `KAMORI_SMALL_BODY_TIMEOUT_SECONDS`, `KAMORI_MAX_BODY_TIMEOUT_SECONDS`); `large_body_deadline(content_length) -> Duration` = 90 с + длина / 125 000, не больше `max_total`; `request_guard` оборачивает тело `DeadlineBody::new(total, TimeoutBody::new(idle, body))` для всех маршрутов. axum по умолчанию превращает ошибку тела в 400, поэтому 408 `request_timeout` ставит извлекатель `MsgPack` (`common/msgpack.rs`), находя `TimeoutError` в источнике ошибки тела; им же читают загрузку объектов, смену и запись. Там же `LengthLimitError` → 413 `payload_too_large` (сейчас 400).
  - Caddy: `servers { timeouts { read_header 10s read_body 12m idle 2m } }`. Compose: `mem_limit` у `cloud` — предварительно `1g`; если удвоенный пиковый RSS задачи 8a больше, — он, округлённый вверх до 256 МиБ.

- [ ] **Step 1: Тесты** (PG; тело — поток с паузой 3 с). Токен тестов истечения подписывается вручную с `exp = now − 58 с`: у проверки JWT допуск 60 с (`platform/jwt.rs:99`), поэтому при допуске токен ещё действителен, а после паузы — уже нет; на нынешнем коде эти тесты падают с 401.

- Смена: `a_rotation_whose_token_expires_mid_upload_succeeds`; защитные (обработчик и сейчас проверяет после тела): `a_rotation_whose_session_is_revoked_mid_upload_is_refused`, `a_rotation_whose_device_is_revoked_mid_upload_is_refused`, `a_membership_change_mid_upload_is_refused` (ничего не записано).
- Запись и объекты: `an_append_whose_token_expires_mid_upload_succeeds`, `a_blob_upload_whose_token_expires_mid_upload_succeeds`, `a_large_route_without_admission_is_refused`, `an_expired_session_row_is_refused_after_upload`, `an_oversized_body_is_413`; защитные: `an_append_whose_device_is_revoked_mid_upload_is_refused`, `an_append_after_a_demotion_mid_upload_is_read_only`, `an_append_whose_session_is_revoked_mid_upload_is_refused`, `a_blob_upload_whose_session_is_revoked_mid_upload_is_refused`, `a_blob_upload_whose_device_is_revoked_mid_upload_is_refused`, `a_blob_upload_after_a_demotion_mid_upload_is_refused`.
- Бюджет: `slow_rotations_do_not_make_appends_busy` (две смены висят на теле: `POST /operations` — 200, третья смена — 503, вторая смена того же сеанса — 503), `a_dropped_rotation_frees_its_session_slot`.
- Сроки тела (в тесте 1 и 3 с): `a_stalled_body_is_cut_after_the_idle_timeout` (408, не 400), `a_trickling_body_is_cut_at_the_total_deadline`, `a_large_body_gets_a_deadline_by_its_size`, `body_timeouts_must_be_ordered`. Go: `TestCaddyTimeoutsCoverTheLongestBodyDeadline` (`read_header`, `idle`, `read_body` ≥ 660 с), `TestCloudHasAMemoryLimit`.

Run: `cargo test -p cloud-server -- mid_upload admission session_row rotation body`; `cd infra && go test ./...`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `cargo test -p cloud-server`; `bun run acceptance:smoke`; `bun run wasm:build`; `bun run wasm:check`. Expected: PASS.

`git commit -m "cloud-server: admit large requests once, bound their body reads and keep rotations from starving writes"`

---

### Task 9: Лимит журнала — расход, два предела, смена ключей ради приглашения (S1 сервер, перенос 2Б)

**Files:**
- Create: `srv/features/common/storage.rs`
- Modify: `srv/features/operations/{dto,services,repositories}.rs`, `srv/features/spaces/{dto,services,repositories}.rs`, `srv/platform/config.rs`, `srv/platform/test_support.rs`, `apps/cloud-server/README.md`, `infra/main.go` (удалить `KAMORI_MAX_SNAPSHOT_BYTES`)

**Interfaces:**
- Produces:
  - `StorageUsage { space_used_bytes: u64, space_soft_limit_bytes: u64, space_hard_limit_bytes: u64, account_state: AccountStorageState, account_used_bytes: Option<u64>, account_soft_limit_bytes: Option<u64>, account_hard_limit_bytes: Option<u64> }`; `AccountStorageState` = `"ok" | "soft" | "hard"`; числа аккаунта — только владельцу.
  - `soft_limit(hard: u64) -> u64` = ⌊hard × 9 / 10⌋ (через `u128`).
  - Поле `storage` в `AppendOperationResponse`, `ListOperationsResponse`, `SpaceSummary` и ответе создания пространства. Пределы — действующие значения (`effective_u64_values`).
  - `RevokeMemberResult::QuotaExceeded`: только при `target_user_id = None`, под блокировками пространства и владельца: расход + снимки (`nonce + ciphertext + signature + 192`) больше мягкого предела пространства или аккаунта → 429 `quota_exceeded`, ничего не записано.
  - `Config.max_snapshot_bytes` и `KAMORI_MAX_SNAPSHOT_BYTES` удаляются (config, README, `infra`); проверка `max_operation_bytes ≤ max_operation_page_bytes` остаётся.

- [ ] **Step 1: Тесты** (PG, кроме unit)

- `append_reports_usage_and_both_limits`, `list_reports_usage`, `space_list_reports_usage`, `a_member_sees_the_account_state_but_not_the_owner_numbers`.
- `soft_limit_is_ninety_percent_rounded_down` (1000 → 900, 999 → 899, `u64::MAX` без переполнения).
- `an_invite_rotation_over_the_soft_limit_is_refused` (85 % + снимки → 91 %: 429, эпоха и расход прежние), `an_invite_rotation_under_the_soft_limit_passes` (защитный), `an_account_over_the_soft_limit_refuses_an_invite_rotation`.
- `a_removal_rotation_over_the_hard_limit_passes` (защитный; расход 101 %: удаление проходит).
- `the_hard_limit_refuses_any_append` (защитный), `operation_bytes_must_still_fit_a_page` (config, `platform/config.rs:482`), `storage_usage_round_trips_in_msgpack`.

Run: `cargo test -p cloud-server -- usage account_state soft_limit rotation hard_limit fit_a_page`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `cargo test -p cloud-server`; `cd infra && go test ./...`; `bun run acceptance:smoke`. Expected: PASS.

`git commit -m "cloud-server: report log usage with soft and hard limits and refuse invite rotations over the soft one"`

---

### Task 10: Очистка растущих таблиц (S2)

**Files:**
- Create: `mig/202612070002_cleanup_indexes.sql`
- Modify: `srv/platform/maintenance.rs`

**Interfaces:**
- Produces:
  - Индексы: `refresh_tokens (replaced_by_token_id) WHERE replaced_by_token_id IS NOT NULL` и по колонке окна, где его нет: `admin_sessions`, `security_space_invites (expires_at)`, `security_events (created_at)`, `blob_egress_reservations (completed_at) WHERE completed_at IS NOT NULL`, `blob_egress_usage_buckets (window_kind, window_start)`, `signup_completions (created_at)`.
  - `cleanup_expired_rows(state: &AppState) -> anyhow::Result<CleanupReport>` — окна из «Итогов» (`security_events` — 90 дней); токен обновления удаляется, только если истёк больше 30 дней назад **и** на него не ссылается через `replaced_by_token_id` строка, которая сама ещё в окне (истёкшая цепочка уходит за один проход). Пакеты по 1000, до 10 на таблицу, под `pg_try_advisory_lock(44200621)`; вызывается после `cleanup_stale_downloads`. `CleanupReport` — числа по таблицам, `info`.

- [ ] **Step 1: Тесты** (PG)

- `refresh_cleanup_keeps_the_reuse_window` (истёк 29 дней назад — строка есть, предъявление отзывает все сеансы; 31 день — удалена).
- `a_replacement_is_kept_while_its_predecessor_is_in_the_window` (потомок истёк 31 день назад, предок — 29: потомок не удалён, повтор предка отзывает сеансы).
- `cleanup_during_a_refresh_rotation_breaks_nothing` (удаление предка за окном одновременно с заменой его потомка: замена проходит, цепочка потомка цела, предок удалён).
- `replaced_by_token_id_is_indexed`, `each_growing_table_is_cleaned_after_its_window` (строка чуть внутри окна остаётся, чуть снаружи удаляется; `security_events` — 90 дней).
- `an_expired_chain_is_cleaned_in_one_pass` (50 связанных строк за окном удалены за один проход).
- `cleanup_deletes_in_batches` (2 500 строк за проход; ни один оператор не трогает больше 1000), `cleanup_runs_on_one_node_at_a_time`.

Run: `cargo test -p cloud-server -- cleanup cleaned replacement replaced_by`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1. Expected: PASS.

`git commit -m "cloud-server: clean expired tokens, sessions, invites and ledgers in batches"`

---

### Task 11: Заблокированный участник и выход по токену доступа (S3, D6 сервер)

**Files:**
- Modify: `srv/features/spaces/{dto,repositories,services}.rs`, `srv/features/common/authz.rs`, `srv/features/auth/services/sessions.rs`, `srv/features/auth/handlers/integration_tests.rs`

**Interfaces:**
- Produces:
  - `SpaceMemberSummary.suspended: bool` (`#[serde(default)]`); `list_members` возвращает заблокированных, фильтр `deleted_at IS NULL` остаётся; `suspended = true` видит только владелец пространства, остальным — `false`. Членство при блокировке не снимается. `MobileSpaceMemberSummary` лишнее поле пропускает, перегенерация FRB не нужна.
  - `authorize_principal_with_device_policy` становится `pub(crate)`. `/auth/logout` без `refresh_token`, но с действующим токеном доступа (`…(…, false)`) отзывает сеанс `session_id` и отвечает `revoked: true`; без того и другого — 400, но только для передачи токена в теле: при передаче через cookie без cookie и без токена доступа ответ остаётся 200 `revoked: false` с очисткой cookie, как сейчас.

- [ ] **Step 1: Тесты** (PG)

- `a_suspended_member_is_listed_with_a_mark`, `a_non_owner_does_not_see_the_suspension_mark`, `suspension_keeps_the_membership` (защитный), `an_invite_rotation_with_a_suspended_member_passes` (пакеты восстановления строятся из ответа `GET /spaces/{id}/members`, поэтому сначала падает), `the_owner_can_remove_a_suspended_member` (защитный), `suspended_member_summary_round_trips_in_msgpack`.
- `logout_with_only_an_access_token_revokes_its_session` (токен доступа после выхода — 401, токен обновления сеанса не обновляется), `logout_with_an_access_token_revokes_only_its_own_session`, `logout_with_nothing_is_still_a_bad_request` (защитный), `cookie_logout_without_a_cookie_still_clears_it` (защитный).

Run: `cargo test -p cloud-server -- suspen logout`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run acceptance:smoke`. Expected: PASS.

`git commit -m "cloud-server: list suspended members to the owner and revoke a session by its access token"`

- [ ] **Step 4: Перед push PR 2** — байты модулей из образа (или артефакт) и `bun run wasm:check`; ревью безопасности серверных тем Fable (допуск, выход по токену доступа, `/auth/refresh` при сбое Valkey, лимит опроса, CORS на отказах, очистка токенов); находки — до push.

---

### Task 12: Ядро — мягкий предел (S1 клиенты)

**Files:**
- Modify: `lbr/{cloud,cache,mod,types,dav}.rs`, `web/lib/sync/engineText.ts`, `mob/i18n/app_localizations.dart`, `mob/rust/rust_bridge_mock.dart` (виджет-тест отказа), модули WASM

**Interfaces:**
- Consumes: поля `storage.space_used_bytes`, `storage.space_soft_limit_bytes`, `storage.account_state` в ответах операций (задача 9).
- Produces:
  - Таблица кэша `space_storage (space_id PRIMARY KEY, space_used, space_soft, account_state, updated_at_ms)`, обновляется из каждого ответа `POST`/`GET /operations`; `space_storage(space_id) -> Option<SpaceStorage>` — внутренний вызов ядра для `frb_api/invites.rs` (поверхность FRB не меняется) и сообщение движка web `spaceStorage`.
  - Создание, правка и восстановление (`upsert_pim_*`, `restore_*`) отказывают `SpaceFull`, код `space_full`, до записи, если `space_used` + размер неотправленных правок пространства ≥ `space_soft` или `account_state ≠ "ok"` (иначе устройство без сети набрало бы правок больше оставшихся 10 %); удаление принимается. Без данных — разрешено. DAV: `PUT` → 507, `DELETE` проходит.
  - Фраза `space_full` (RU/EN): «В этом пространстве почти не осталось места: создавать и менять элементы нельзя, удалять можно. Удаление место не освобождает. Место освободит владелец сервера, подняв предел; новые элементы можно создавать в новом пространстве». Если предел у аккаунта владельца (`account_state ≠ "ok"`), код `owner_storage_full` и фраза «У владельца пространства кончается место: создавать и менять элементы нельзя, удалять можно. Сообщите владельцу».

- [ ] **Step 1: Тесты**

- Нативные: `a_create_over_the_soft_limit_is_refused`, `an_edit_over_the_soft_limit_is_refused`, `a_deletion_over_the_soft_limit_is_accepted`, `an_owner_account_over_the_soft_limit_refuses_writes`, `the_soft_limit_follows_the_latest_answer`, `a_refused_create_writes_nothing`, `unsent_edits_count_toward_the_soft_limit`, `dav_put_over_the_soft_limit_is_507`, `dav_delete_over_the_soft_limit_is_accepted`.
- Bun: `space_full_has_a_phrase`, `owner_storage_full_has_a_phrase`; Flutter: то же. Набранное не теряется: приёмка `a_refused_save_keeps_the_form_and_its_text` (`web-sync.spec.ts`); Flutter-виджет `a refused save keeps the editor and its text`.

Run: `cargo test -p crypto-core-lib -- soft_limit refused_create`; `bun test apps/web-frontend/src/lib/sync`; `cd apps/kamori-mobile && flutter test`; `bash scripts/acceptance.sh web`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `cargo test -p crypto-core-lib --features frb`; clippy ядра для wasm32 (`web-runner`); `bun run wasm:build`; `bun run wasm:check`; `bun run --cwd tests/acceptance engine`. Expected: PASS.

`git commit -m "crypto-core-lib: refuse creating and editing items in a space over its soft log limit"`

---

### Task 13: Смена ключей на клиентах — таймаут по размеру, свежий токен, точный повтор, отказ до отправки (S7 и S1 клиенты)

**Files:**
- Modify: `core/frb_api/{invites,transport}.rs`, `web/lib/api/{msgpack,cloud}.ts`, `ws` (`rotateSpaceKeyForMembershipChange`), `web/lib/sync/engineText.ts`, `mob/i18n/app_localizations.dart`, `acc/specs/web-sync.spec.ts`, модули WASM

**Interfaces:**
- Consumes: 503 `server_busy` (задачи 8a и 8b), 429 `quota_exceeded` при смене (задача 9), `space_storage` (задача 12).
- Produces:
  - `rotation_timeout(body_len: usize) -> Duration` = 90 с + `body_len / 125_000` с, не больше 600 с (ядро и `rotationTimeoutMs(bodyBytes)` в web); сроки и паузы передаются параметром `RotationTiming`, тесты задают миллисекунды; срок попытки — меньшее из него и остатка общего срока операции `ROTATION_TOTAL_BUDGET` = 15 минут. Перед первой отправкой клиент принудительно обновляет токен доступа.
  - Ядро: `post_rotation<T>(path: &str, body: Vec<u8>) -> Result<T, String>` отправляет одни и те же байты; после клиентского таймаута и 408 — не больше одного повтора; после сбоя соединения, 5xx, `server_busy` и 429 `rate_limited` — через 5 с или по `Retry-After`, не меньше 5 с (`server_busy` из `request_guard` приходит, пока тело ещё идёт, и клиент может увидеть обрыв); всего не больше трёх отправок тела. 409, 429 `quota_exceeded` (различаются по коду) и прочие 4xx не повторяются. Web: `postMsgpack(…, { timeoutMs })` у `rotateSpaceKey` и `revokeSpaceMember`, `ws` повторяет тот же `payload` по тем же правилам.
  - Перед сборкой снимков приглашения ядро и `ws` читают `space_storage`: предел достигнут → отказ сразу, ничего не собирается и не отправляется. После сборки снимков и до отправки — вторая проверка, как у сервера: `space_used` + начисление снимков > `space_soft` → отказ. Фраза `quota_exceeded` при смене (RU/EN): «Пригласить нельзя: в пространстве почти не осталось места. Каждое приглашение записывает копию всех элементов».
  - 409 от `base_space_seq` или эпохи (другой участник записал во время отправки): клиент один раз синхронизируется, собирает снимки заново с новым `rotation_id` и отправляет; второй 409 — «Пространство изменилось во время смены ключей. Повторите позже» (RU/EN).
  - После исчерпания повторов или общего срока клиент один раз синхронизируется и проверяет эпоху: если смена прошла — успех; иначе «Смена ключей не подтверждена сервером. Синхронизируйте и повторите» (RU/EN), новый ключ не регистрируется.

- [ ] **Step 1: Тесты**

- Нативные: `rotation_timeout_grows_with_the_body` (пустое тело — 90 с; 29 МБ — 322 с; 100 МБ — 600 с), `a_timed_out_rotation_is_retried_once` (имитация сервера дважды молчит дольше таймаута: две попытки, байты равны, `rotation_id` один), `rotation_retries_after_server_busy`, `rotation_does_not_retry_a_conflict`, `rotation_does_not_retry_quota_exceeded`, `rotation_retries_rate_limited`, `a_rotation_sends_its_body_at_most_three_times`, `an_invite_over_the_soft_limit_is_refused_before_upload` (сервер запросов смены не получил), `a_rotation_starts_with_a_fresh_token`, `a_rotation_stops_at_the_total_budget`, `a_conflict_resyncs_and_rebuilds_once` (первая отправка — 409, вторая с новыми снимками — успех; второй 409 — текст), `an_invite_whose_snapshots_exceed_the_soft_limit_is_refused_before_upload`, `an_unconfirmed_rotation_checks_the_epoch_first`, `rotation_waits_at_least_five_seconds_after_server_busy`.
- Bun: `a_rotation_request_timeout_follows_its_size`, `a_timed_out_rotation_is_resent_once_with_the_same_bytes`, `quota_exceeded_on_rotation_has_a_phrase`, `a_rotation_conflict_rebuilds_once`; Flutter: `invite quota phrase`.
- Приёмка (`web-sync.spec.ts`, прокси): `a_rotation_whose_answer_is_lost_is_retried_and_succeeds` (прокси закрывает соединение после ответа сервера, а не молчит: таймаут Playwright — 60 с; одна новая эпоха, приглашение создано).

Run: `cargo test -p crypto-core-lib --features frb -- rotation invite_ conflict_resyncs`; `bun test apps/web-frontend/src/lib/api`; `cd apps/kamori-mobile && flutter test`; `bash scripts/acceptance.sh web`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run wasm:build`; `bun run wasm:check`. Expected: PASS.

`git commit -m "clients: size the key rotation timeout by its body, resend the same bytes and refuse over-limit invites before upload"`

---

### Task 14: Desktop — вход через браузер переживает сбои, выход без токена обновления (S6, D6)

**Files:**
- Modify: `desk/src-tauri/src/commands/auth.rs`, `desk/src-tauri/src/models.rs`, `desk/src/lib/pages/LoginPage.svelte`, `desk/src/lib/tauri.ts`, `desk/src/lib/i18n.ts`, `acc/specs/desktop-ui.spec.ts`

**Interfaces:**
- Consumes: `/auth/logout` с токеном доступа (задача 11), 429 с `Retry-After` (задача 5).
- Produces:
  - `poll_browser_login`: 429, 5xx, `offline`, таймаут → `BrowserLoginPollResponse { status: "retry", retry_after_seconds: Option<u64>, .. }`, попытка остаётся; неизвестная или истёкшая — ошибка, как сейчас.
  - `LoginPage.svelte`: на `retry` ждёт `min(max(retry_after, poll_interval), 30)` с и показывает «Нет связи с сервером, продолжаем ждать подтверждения» (RU/EN), до срока попытки.
  - `IssuedSession::new(http, base, refresh_token: Option<String>, access_token: Option<String>)`; `revoke()` без токена обновления шлёт `/auth/logout` с `Authorization: Bearer`.

- [ ] **Step 1: Тесты**

- Rust: `browser_poll_429_keeps_waiting`, `browser_poll_503_keeps_waiting`, `browser_poll_refused_connection_keeps_waiting`, `browser_poll_unknown_flow_still_fails`, `a_session_without_a_refresh_token_is_revoked_with_its_access_token`.
- UI gate: `browser sign-in keeps waiting through 429, 503 and a dropped connection` (подменённый IPC: `retry` три раза, затем `approved`).

Новых зависимостей не добавлять; если без них нельзя — пересобрать модули WASM.

Run: `cargo test -p kamori-desktop -- browser_poll session_without`; `bun run --filter kamori-desktop test`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `cargo clippy --workspace --all-targets -- -D warnings`. Expected: PASS.

`git commit -m "desktop: keep waiting for a browser sign-in through server errors and revoke sessions without a refresh token"`

---

### Task 15: Телефон — удаление правки с ожидаемым числом (D9)

**Files:**
- Modify: `core/frb_api.rs` (объявление `mobile_discard_blocked_edit`), `core/frb_api/bridge.rs` (реализация), `core/frb_generated.rs`, `mob/rust/gen/*`, `mob/rust/{rust_bridge_api,rust_bridge_frb,rust_bridge_mock}.dart`, `mob/state/bridge_controller.dart`, `mob/ui/held_edits_screen.dart`, тесты `core/frb_api/credential_tests.rs` и `apps/kamori-mobile/test/`, модули WASM

**Interfaces:**
- Produces: `mobile_discard_blocked_edit(lease, space_id: String, operation_id: String, shown_dependents: u32) -> Result<u32, String>`; ошибка с кодом `edit_changed`. Dart: `discardBlockedEdit(edit)` передаёт `edit.dependents`; при `edit_changed` контроллер перечитывает правки, экран спрашивает с новым числом; без подтверждения ничего не удаляется.

- [ ] **Step 1: Тесты** — Rust: `mobile_discard_with_a_changed_chain_is_edit_changed` (между показом и удалением добавлена зависимая правка → отказ, ничего не удалено); прежние тесты удаления зелёные. Flutter: `discard passes the shown count`, `discard asks again when the chain changed`.

Run: `cargo test -p crypto-core-lib --features frb mobile_discard`; `cd apps/kamori-mobile && flutter test`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces; `flutter_rust_bridge_codegen generate`.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `flutter analyze`; проверка FRB из задачи 2; `bun run wasm:build`; `bun run wasm:check`. Expected: PASS.

`git commit -m "mobile: discard a stuck edit only with the number of dependants the user confirmed"`

---

### Task 16: Web — CSP воркеров и пометка заблокированного (W15, S3)

**Files:**
- Create: `apps/web-frontend/csp.config.js`
- Modify: `apps/web-frontend/vite.config.ts`, `scripts/frontend-server.mjs`, `scripts/frontend-server.test.mjs`, `acc/specs/web-engine.spec.ts`, `ws`, `web/lib/api/cloud.ts`, `acc/specs/{smoke,sharing}.spec.ts`

**Interfaces:**
- Produces:
  - `apps/web-frontend/csp.config.js` — модуль без побочных действий и без других импортов: `cspDirectives(apiOrigin: string) -> { page, worker }` и чистая `cspHeader(directives): string`; `page` идёт в `vite.config.ts`; `worker` = `default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self' <API>`. Плагин сборки (`writeBundle`) пишет `build/worker-csp.json` с готовыми строками обеих политик.
  - `scripts/frontend-server.mjs` ничего не импортирует из приложения (в рабочий образ копируются только `build/` и `server.mjs`; этот же файл служит `admin-frontend`): читает `build/worker-csp.json`, если файл есть, и ставит `worker` на `/_app/immutable/workers/*`, `page` — на `/service-worker.js`; без файла (admin) заголовков не ставит.
  - Сервер стенда движка импортирует `cspDirectives` и `cspHeader` из `csp.config.js` и ставит скрипту воркера `cspHeader(cspDirectives(<свой адрес>).worker)`.
  - `SpaceMemberSummary.suspended?: boolean`; список участников владельца показывает «заблокирован» (RU/EN), кнопка удаления остаётся.

- [ ] **Step 1: Тесты**

- `frontend-server.test.mjs` (собранный web): `engine worker scripts carry the worker CSP` (заголовок равен `cspHeader(cspDirectives(<API сборки>).worker)`, не содержит `api.github.com`), `the service worker carries the page CSP`, `admin-frontend starts without worker-csp.json`.
- Smoke: `@smoke the engine worker is served with a CSP`.
- Стенд движка (`acc/specs/web-engine.spec.ts`, собранного web не требует): `the engine runs under the production worker CSP` (запуск, запись, синхронизация) и `the worker CSP refuses a foreign fetch` (`fetch` из воркера на чужой адрес отклонён политикой) в Chromium, Firefox и WebKit. Если браузер политику ответа скрипта воркера не применяет — записать в отчёт и в C35.
- Приёмка: `a_suspended_member_is_marked_and_can_be_removed` (`sharing.spec.ts`; блокировка через операторскую консоль стенда, если помощника нет — запросом к PostgreSQL стенда).

Run: `bun run --filter web-frontend build && node --test scripts/frontend-server.test.mjs`; `bun run --cwd tests/acceptance engine`; `bun run acceptance:smoke`; `bash scripts/acceptance.sh web`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run --filter web-frontend check`; `bun run --filter web-frontend test:unit`. Expected: PASS.

`git commit -m "web: serve engine workers with their own narrow CSP and mark suspended members for the owner"`

---

### Task 17: Web — правки под прежним адресом API (W27)

**Files:**
- Create: `web/lib/sync/unsentElsewhere.ts`, `web/lib/sync/unsentElsewhere.test.mjs`
- Modify: `web/lib/stores/app.ts`, `web/lib/engine/{apiOrigin,leader,files}.ts`, `ws`, `acc/specs/web-sync.spec.ts`

**Interfaces:**
- Produces:
  - `previousCloudBaseUrls(): string[]` — `storedCloudBaseUrl` при замене сохраняет прежний адрес в `kamori-web:previous-api` (до 5, без повторов).
  - `recordUnsent(scope: string, origin: string, count: number): void` — ведущая вкладка ставит или снимает `kamori-web-engine:unsent:<scope>` по событию `status` (неотправленные + застрявшие); `unsentElsewhere(username: string, currentBaseUrl: string, previous: string[]): Promise<string[]>` — адреса, для которых `accountScope(адрес, username)` отмечен. `removeDirectory` в `files.ts` (удаление аккаунта) снимает отметку своего `scope`.
  - При входе и разблокировке — постоянное уведомление RU/EN: «В этом браузере остались неотправленные правки этого аккаунта для сервера <адрес>. Они не удалены; отправить их может только Kamori, работающий с этим сервером».

- [ ] **Step 1: Тесты**

- Bun: `a_scope_with_unsent_edits_is_marked_and_cleared`, `a_previous_api_with_unsent_edits_is_named`, `the_current_api_is_not_named`, `another_account_is_not_named`, `the_previous_api_address_is_kept`, `deleting_the_account_removes_its_unsent_mark`.
- Приёмка: `edits_left_under_a_previous_api_are_reported` (`web-sync.spec.ts`).

Run: `bun test apps/web-frontend/src/lib/sync`; `bash scripts/acceptance.sh web`. Expected: FAIL.

- [ ] **Step 2: Реализация** — по Interfaces.
- [ ] **Step 3: Проверить и сделать коммит.** Run: шаг 1; `bun run --filter web-frontend check`; `bun run --cwd tests/acceptance engine`. Expected: PASS.

`git commit -m "web: name edits left unsent under a previous API address"`

---

### Task 18: Документы, проверка, ревью безопасности

**Files:**
- Modify: `SPEC.md` (§10 и раздел смены ключей), `docs/ROADMAP.md`, `AGENTS.md`, `apps/cloud-server/README.md`, `docs/CAVEATS.md`, `docs/runbooks/owner-manual-checks.md`, спецификация (текст этапов 3, 4, 5, 7 и реестр), этот план («Итоги выполнения»)

- [ ] **Step 1: Документы**

- SPEC §10: два предела (90 % соблюдают клиенты, 100 % — сервер); числа пространства видит любой участник, числа аккаунта — только владелец, участник — состояние аккаунта; удаление элементов не освобождает место; выходы — поднять предел или удалить пространство (объём вернётся аккаунту после 30 дней в корзине); смена ради приглашения отклоняется сверх мягкого предела, ради удаления участника — никогда.
- SPEC, смена ключей: пределы одной смены (10 000 снимков и 25 МиБ или сниженные в задаче 8a), таймаут 90 с + размер / 125 000 Б/с до 10 минут, вся операция до 15 минут, нижняя граница канала 1 Мбит/с, проверка при допуске, не больше двух смен на процесс, точный повтор с тем же `rotation_id`, одна пересборка после 409. ROADMAP: поэтапная смена ключей отложена.
- Спецификация: в «Этапе 3» фраза про расход по аккаунту исправляется под C39 (решение владельца 7 декабря 2026); D7 вписывается в текст «Этапа 5», D8 — в «Этап 4», подплан 5; в «Этап 7» — повтор замера смены ключей на настоящем сервере и проверка, что ни один узел перед Caddy не обрывает отправку раньше 11 минут (смена на 25 МиБ по медленному каналу); реестр: S1–S12, D6, D9, W15, W18, W20, W27 — «исправлено» с тестами, D7 → 5, D8 → 4.
- `AGENTS.md`: `KAMORI_TEST_VALKEY_URL`, сборка WASM в образе, проверка FRB в CI, запрет перенастройки машины Podman. README сервера: `KAMORI_SHUTDOWN_GRACE_SECONDS`, сроки чтения тела, `KAMORI_MAX_CONCURRENT_ROTATIONS`, `storage recount`, удалённый `KAMORI_MAX_SNAPSHOT_BYTES`, тесты с Valkey.
- CAVEATS (по-русски, формат файла):
  - C35 — дописать «Пересмотр (этап 3)»: воркеры движка получают свою узкую политику;
  - C39 — участник видит состояние аккаунта владельца (принято владельцем 7 декабря 2026);
  - C40 — мягкий предел соблюдают только клиенты, на жёстком пределе удалять нельзя; завышенный счётчик чинит оператор командой `storage recount`;
  - C41 — удаление участника не ограничено лимитом журнала;
  - C42 — заблокированный участник получает ключи новой эпохи;
  - C43 — окно обнаружения повторного токена 30 дней после истечения;
  - C44 — события безопасности (IP и user-agent) хранятся 90 дней (решение владельца 7 декабря 2026);
  - C45 — опрос входа ограничен по попытке, а не по IP;
  - C46 — отметка о неотправленных правках web лежит открыто; правки под прежним адресом остаются неотправленными, пока этот адрес не обслуживается;
  - C47 — при остановке запросы дольше 20 с обрываются;
  - C48 — чтение без блокировок: бывший участник получает снимок, взятый до фиксации его отзыва;
  - C49 — отказ без блокировки: повтор операции, вставка которой ещё не зафиксирована, может получить отказ; клиент снимает её, увидев в журнале;
  - C50 — DAV 507: Apple Calendar может оставить у себя событие, которое Kamori отклонил;
  - C51 — при сбое Valkey синхронизация и `/auth/refresh` идут без ограничителя (принято владельцем 7 декабря 2026);
  - C52 — любой узел перед Caddy (балансировщик или прокси) может оборвать отправку раньше 11 минут, и до этапа 7 это не проверено: большая смена ключей или загрузка объекта по медленному каналу может оборваться; клиент повторит один раз и покажет «не подтверждена», данные не теряются; медленный клиент с сеансом держит соединение до 11 минут;
  - C53 — проверка при допуске: запрос большого маршрута, допущенный со свежим токеном доступа, принимается и после истечения токена; после чтения тела в базе проверяются только сеанс, устройство, блокировка аккаунта и (в транзакции) членство (решение владельца 7 декабря 2026);
  - C54 — `mem_limit` контейнера `cloud` предварительный: выход за него убивает процесс и обрывает все текущие запросы (данные не теряются, транзакции откатываются); число уточняется замером задачи 8a и в этапе 7.
- Ручные проверки (по-английски, раздел по клиенту, этап «3»):
  - desktop: сеть выключена на 30 с во время ожидания входа через браузер → вход завершается;
  - web: приглашение в пространстве с тысячами элементов при исходящем канале 1 Мбит/с (свой профиль DevTools; готовые пресеты 3G медленнее границы) → проходит без «rotation id is bound»;
  - web и телефон: пространство выше мягкого предела → создание и приглашение отклонены с текстом, удаление работает; Apple Calendar через мост → ошибка при новом событии;
  - этап 7: a 25 MiB rotation over a slow link passes through the real load balancer and every node in front of Caddy;
  - локальный сервер: `docker compose restart cloud` во время синхронизации → правки сохранены, синхронизация продолжается.

- [ ] **Step 2: Байты из образа** — промежуточные коммиты могли нести нативные байты. Пересобрать оба модуля в образе (или взять артефакт задания `wasm` с головного коммита) и закоммитить при расхождении. Run: `bun run wasm:build`; `git status --porcelain -- apps/web-frontend/src/lib/wasm`. Expected: пусто, в манифестах `platform: "linux/amd64"`.

- [ ] **Step 3: Полная проверка** — контейнеры из Global Constraints.

Run, каждую отдельно, с кодом выхода: `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets -- -D warnings`; clippy `web-runner` для wasm32; `cargo test --workspace` с PostgreSQL и Valkey; `cargo test -p crypto-core-lib --features frb`; замеры задачи 8a (`--ignored`); `bun run wasm:check`; проверка FRB (`generate` + `git status --porcelain`); `bun run verify`; `bun run --cwd tests/acceptance check`; `bun run --cwd tests/acceptance engine`; `bun run acceptance:smoke`; `bash scripts/acceptance.sh web`; `bun run acceptance:full`; `cd apps/kamori-mobile && flutter analyze && flutter test`; `cd infra && go test ./...`.
Expected: PASS каждой; рабочее дерево чистое; свои контейнеры удалены.

- [ ] **Step 4: Итоговое ревью и ревью безопасности (решение 15, Fable)** — отдельное ИИ-ревью с позиции атакующего; серверные темы уже прошли ревью перед push PR 2 (задача 11, шаг 4), здесь — повторно вместе с клиентскими. Темы: выход по токену доступа; `/auth/refresh` при сбое Valkey; лимит опроса по попытке и место счётчика; проверка при допуске и отзыв во время отправки; сроки чтения тела, бюджет смен и slowloris; CORS на отказах; раскрытие расхода участнику; пометка блокировки только владельцу; окна очистки и обнаружение повторного токена; отказ без блокировки; CSP воркеров; отметка W27 в `localStorage`; цепочка поставки образа WASM. Находки и решения — в «Итоги выполнения»; принятые риски — в CAVEATS.

`git commit -m "docs: describe log limits, rotation bounds and the stage 3 server behaviour"`

## Итоги выполнения

Решения, принятые по ходу выполнения, и отложенные мелочи записываются ниже.

| Решение | Почему | Цена, если неверно |
|---|---|---|
| Задача 1: локальная сборка в образе linux/amd64 невозможна (в машине Podman нет эмуляции x86_64, а менять машину нельзя); промежуточные коммиты несут нативные байты (`builder.platform: "native"`), канонические байты образа приходят артефактом задания `wasm` | Машину Podman перенастраивать нельзя | Первый запуск `Containerfile` в CI мог потребовать раунда исправлений после push |
| Задача 1: rust-std для wasm32 и `wasm-bindgen-cli` берутся из архивов с закреплённым SHA-256, а не только по версии | W18 требует Rust, wasm-bindgen и LLVM из архивов с контрольной суммой | Лишний раунд и пересборка манифестов |
| Задача 2: проверка типов приёмки идёт и в задании `server-image` | Спеки и `support` ставят `server`, а не `frontend`: PR только со спеками иначе не проверялся | Путь, который не ставит ни `server`, ни `frontend`, проверку пропускает (тест детектора это охраняет) |
| Задача 6: запись об обрыве при остановке — C47, а не C39 | Номера C39–C54 были зарезервированы планом | Нет |
| Задача 7: `Bitmap Heap Scan` по `devices`, чей `Index Cond` стоит на дочернем `Bitmap Index Scan` по `idx_devices_user_active`, считается «запросом по индексам» | Смысл требования — без последовательного чтения `devices`; простой `Index Scan` потребовал бы принуждать планировщик | Буквальное прочтение требования захочет `Index Scan` |
| Задача 8a: падение записей на 13,7 % в разных сессиях — дрейф машины; решают сравнения через раз в одной сессии (−1,7 % и −0,1 %), переключатель триггера закоммичен в замере | Тот же код в разных сессиях расходится примерно на 8 % | Настоящее падение до 10 % выяснится только замером этапа 7 |
| Задачи 5 и 8b: `acceptance:smoke` локально не запускается, PR 2 принимается только с зелёной приёмкой в CI | Память общей машины Podman | Сбой приёмки виден только после push |
| Задача 8b: объявленный `Content-Length` больше предела маршрута отклоняется 413 до мест и байтов бюджета | Иначе один медленный запрос держал весь бюджет 128 МиБ до 660 с | Нет: такие тела маршруты и так отклоняли после чтения |
| Ревью безопасности PR 2 (Fable): добавлены задачи S1 (бюджеты больших запросов и ответов), S2 (сеансы, удаление, мелкие находки, CAVEATS) и S3 (удаление без снимков, пакеты только текущей эпохи) | Решение владельца 7 декабря 2026: исправить все находки до push PR 2 | PR 2 вырос на три задачи |
| S1: срок записи без принятых байтов — 30 с на соединение (`KAMORI_IDLE_WRITE_TIMEOUT_SECONDS`) | Общий срок записи резал бы медленные скачивания объектов, срок простоя — нет | Клиент, застывший больше 30 с посреди ответа, обрывается и повторяет |
| S1: общий срок ответа — 90 с + размер / 40 000 Б/с, не больше 660 с | Нижняя скорость около 318 кбит/с для самой большой строки, почти ничего лишнего для малых страниц | Устройство медленнее не получает самую большую строку (C54) |
| S1: один ответ аккаунта без других ответов в работе может выйти за долю 40 МиБ, но не больше бюджета минус самая большая страница (70,9 МиБ); пустые ответы проходят и рядом с таким | Оставляет место самой большой странице любого другого аккаунта | Список участника больше 70,9 МиБ отказывает до очистки этапа 4 (C54) |
| S1: малые списки (сеансы, устройства, passkey, участники, предложения, пакеты восстановления) занимают место аккаунта, а не одно из 4 мест сеанса | Страница настроек web запрашивает 6 списков сразу и получала бы 503 на пустом сервере | Один сеанс держит больше 4 малых чтений сразу (каждое ограничено, все — в доле аккаунта) |
| S2: предел пространств на аккаунт `KAMORI_MAX_SPACES_PER_ACCOUNT` = 500, корзина считается | Ограничивает рост при удалениях, список и ответ восстановления (C56) | Пользователю больше 500 пространств отказывают в создании |
| S2: обход цепочки выхода остаётся 16 звеньями, но закрывается в отказ: живое 17-е звено отзывает все сеансы аккаунта | Честный выход старого токена проходит 1–2 звена | Выход с очень старого токена выводит из аккаунта везде (C43) |
| S2: блок Caddy для `/metrics` и `/health/*` без имени хоста пускает только адрес узла мониторинга (Prometheus), а не сверяет заголовок Host | Запрос с чужим Host доходил до этого блока | Смена адреса узла мониторинга ломает сбор метрик (сработает оповещение) |
| S2: потолок удаления — удвоенные жёсткие пределы (500 МБ пространства, 2 ГБ аккаунта) | Решение владельца 8 декабря 2026 | См. C41 |
| S3: удаление участника не отказывает из-за места никогда: `removal_too_large`, затем повтор без снимков | Решение владельца 8 декабря 2026: «это важный UX-момент» | Прежние записи после такого удаления читают не все устройства (C57) |
| S3: `GET /spaces` и `/spaces/trash` отдают пакеты только текущей эпохи, пакет устройства не больше 8 КиБ | Решение владельца 8 декабря 2026 (S3-SEC-15) | Устройство без ключа промежуточной эпохи ждёт этапа 4 (C57) |
| PR 2: `TCP_NODELAY` на принятых соединениях; web отличает сменённое хранилище (`VaultSupersededError`) | Причина нестабильного приёмочного теста: первая порция тела ждала отложенного ACK клиента (около 40 мс на чтение) | Нет |
| PR 3: чтение прежних эпох (13B) и самовосстанавливающая смена ключей перенесены в этап 4; в PR 3 остались отметка в метаданных, уведомление, пять тестов сценариев и серверный тест сохранности пакетов | Решения владельца 8 декабря 2026 по ревью дополнения (Fable): рабочее чтение меняет курсоры ядра и связано с очисткой пакетов этапа 4 | C57 |
| PR 3: добавлена задача 13A — чтения по срокам сервера, повтор `server_busy`, страница 200 и её уменьшение после обрыва, правило выхода | Ревью дополнения: клиенты обрывали чтение через 20 с, и нижняя скорость C54 ни для одного клиента не была верна | C54 |
| Задача 12: `quota_exceeded` остаётся среди причин, которые удержанная правка пробует снова (только размеренная проверка, без немедленного повтора) | Без проверки удержанные правки застряли бы и после того, как оператор поднял предел: приложение восстанавливается само | Удержанная правка проверяет сервер с размеренной частотой, пока пространство полно |
| Задача 13A: выход, который не дошёл до сервера (сеть или 5xx), выводит на устройстве и показывает уведомление «сервер не подтвердил» | Живой сеанс на сервере — факт приватности, о котором нужно знать | Лишнее уведомление в плохой сети |
| Задача 13A: web после 401 Kamori на выходе всё равно обновляет токен и выходит | Безопасная сторона: живой сеанс никогда не называется закрытым | Лишний запрос при выходе |
| Задача 14: «сеанс закроется, когда истечёт» неверно на всех трёх клиентах — текст «если сеансом никто не пользуется, он закроется через 30 дней; закрыть его сейчас можно в списке сеансов web» | Срок токена обновления сдвигается при каждой смене | Нет |
| Задача 14: выход без найденного токена обновления (в том числе ошибка чтения связки ключей), названный подтверждённым, — важное замечание | Нарушало правило 13A: живой сеанс не называется закрытым | Нет |
| Задача 16: приёмка web идёт через прямой прокси на каждый контекст браузера (`newContext({ proxy })`), приложение держит настоящий адрес API | Политика воркера отклоняла запросы на порты прежних прокси; так проверяются рабочие CSP и CORS между адресами | Переделка инфраструктуры тестов |
| Задача 16: `build/worker-csp.json` пишет хук после `sveltekit()`; образ без файла не собирается | adapter-node очищает `build/` после `writeBundle` | Нет |
| Задача 16: стенд движка отдаёт воркеру офлайн-теста политику с адресом закрытого порта | Тест должен падать по своей причине, а не из-за CSP | Нет |
| Задача 16: тест заблокированного участника — в `web-sync.spec.ts` (идёт в PR), блокировка — как в консоли оператора (`suspension_reason` и отзыв токенов) | `sharing.spec.ts` идёт только полным прогоном после слияния | Тест не в том файле, что назван планом |
| Задача 16: у service worker своя узкая политика (`default-src 'none'; script-src 'self'; connect-src 'self'`), политика воркера — на всём `/_app/immutable/` | Решения владельца 9 декабря 2026; работает в Chromium, Firefox и WebKit | C35 |
| Задача 16: WebKit с прокси на контекст: на macOS ошибка Playwright #44444, на Linux маршрутизация верна; WebKit входит в `web-sync` в CI на Linux отдельным PR сразу после PR 3 | Решение владельца 9 декабря 2026 (не принимать «только Chromium») | До этого PR WebKit этот набор не проходит |
| Задача 17: хранятся только отметки `kamori-web-engine:unsent:<scope>` = `{origin}`; список прежних адресов `kamori-web:previous-api` из плана убран, отметки аккаунта находятся перебором ключей | Список переживал «удалить локальные данные», хранил историю серверов, а предел 5 мог выбросить адрес с правками | C46 |
| Задача 18: шаг 2 (байты образа) — артефакт CI после push; команды приёмки шага 3 (`acceptance:smoke`, `scripts/acceptance.sh web`, `acceptance:full`) — только CI; шаг 4 (итоговое ревью и ревью безопасности) — контроллер | Машину Podman нельзя занимать стеком приёмки и сборкой образа | Сбой виден только в CI |
| Задача 18: записи CAVEATS C39–C45, C47–C49, C51–C56 и C58 уже были написаны в задачах; здесь добавлены C46, C50, C57, C59, C60 и пересмотры C35, C41, C43, C52, C53, C54. Обход паузы тела движком web записан пересмотром C54, а не новой записью | Записи пишутся в задаче, где принято решение; существующие не переписываются | Нет |

### Где план устарел

- W27 (задача 17): `previousCloudBaseUrls()` и аргумент `previous` у `unsentElsewhere` не существуют — см. решение выше.
- W15 (задача 16): `/service-worker.js` получает свою узкую политику, а не политику страницы; политика воркера ставится на всё под `/_app/immutable/`, а не только на `workers/`; тест заблокированного участника — в `web-sync.spec.ts`.
- Задача 9 и SPEC: «`/revoke` не отклоняется никогда» уточнено — сверх потолка снимков ответ `removal_too_large`, клиент повторяет без снимков, и удаление проходит при любом расходе (C41).
- Задача 13: пункты 13B (маршрут пакетов прежних эпох, чтение через пакеты восстановления) — в этапе 4 (C57); задача 13A добавлена.
- Задача 18: список CAVEATS в плане написан до задач S1–S3 и дополнения PR 3; номера сверены с файлом.

### Задача 8a — замеры смены ключей (7 декабря 2026)

Машина разработчика: Apple Silicon (macOS), PostgreSQL 18 в контейнере Podman (виртуальная машина Linux), сборка `--release`, по три запуска каждого замера, каждый в отдельном процессе (`--exact --test-threads=1`); ниже медианы. На настоящем сервере замер повторяется в этапе 7.

| Замер | До | После | Запас до 30 с / 90 с (после) |
|---|---|---|---|
| Смена 10 000 потоков × 2 621 Б, тело 30 110 436 Б (28,72 МиБ при пределе маршрута 32 МиБ) | 19,44 с (19,53; 19,02; 19,44) | 0,83 с (0,84; 0,83; 0,83) | 29,17 с / 89,17 с |
| Смена 1 поток × 25 МиБ, тело 26 215 224 Б | 0,29 с | 0,35 с (0,35; 0,34; 0,35) | 29,65 с / 89,65 с |
| Пиковый RSS процесса теста (оба случая, вместе с копией тела у клиента) | 162,7 МиБ | 161,8 МиБ (194,1; 161,8; 161,7) | — |
| Записи в секунду, один писатель, 10 000 записей в одно пространство (построчный и операторный триггер через раз в одной сессии) | 518 | 509 (−1,7 %) | — |
| Записи в секунду, 16 писателей, каждый в своё пространство своего аккаунта, 625 × 16 (так же) | 2 169 | 2 166 (−0,1 %) | — |

- Записи сравнены в одной сессии, через раз (три пары). Отдельные сессии до и после изменения дали 546 → 471 для одного писателя (−13,7 %) и 2 116 → 2 087 для 16: это дрейф машины за час между сессиями (тот же построчный триггер позже дал 518), а не триггер. Порог 10 % не превышен.
- Медиана смены на пределах 0,83 с — меньше 30 с. Тело на пределах (28,72 МиБ) проходит в предел маршрута 32 МиБ. **Пределы смены не меняются: 10 000 снимков и 25 МиБ.**
- Для `mem_limit` задачи 8b: удвоенный пиковый RSS — около 324 МиБ (по худшему запуску — 388 МиБ), меньше предварительного `1g`.

### Отложенные мелочи

Замечания ревью, которые не мешают закрыть этап и не исправлялись.

- **Задача 1.** Общий том `kamori-wasm-target` для разных рабочих копий; нет теста успешной сборки в образе; отказ сборки в образе оставляет в дереве переписанные файлы с меткой `native`; непонятная ошибка при заданном, но отсутствующем `KAMORI_CONTAINER_ENGINE` и без подсказки про `wasm:build:native`; хешируется только `Containerfile`; проверка `Containerfile` — список запретов (нет требования `set -e`, digest в `FROM`); `cp -a` rust-std вкладывается, если каталог уже есть.
- **Задача 2.** `@types/node` сверх брифа; `tests/acceptance/fixtures/*.ts` без проверки типов; `packages/*` не ставит `server` до этапа 3Б; проверка FRB форматирует весь крейт; `cargo-expand` и `wasm-bindgen` закреплены только версией; проверка типов приёмки идёт дважды, когда стоят оба задания.
- **Задача 3.** Тесты готовности проверяют `!= 503`, а не точный код; индекс счётчиков может паниковать на коротком векторе; тест обновления при сбое Valkey проверяет только статус и только отказ соединения; два вызова Valkey на запрос в худшем случае около 2,2 с; прерванная проверка готовности ничего не запоминает.
- **Задача 4.** Ошибка разбора WAL молча даёт 0; запрос архиватора — отдельный проход к базе; 256 сегментов на файл журнала зашиты в код; зависший архив после восстановления после сбоя не виден оповещениям.
- **Задача 5.** Ошибка Valkey при опросе входа даёт 500, а не 503; `Retry-After: 2` при окне 60 с; preflight-запросы больше не считаются метриками; нет теста, что опрос подчиняется пределу API по IP.
- **Задача 6.** Ошибка установки обработчика сигнала сразу останавливает сервер; обслуживание обрывается, а не завершается, и после остановки пишет «pool closed»; `stop_grace_period` 30 с при сроке до 120 с; сообщение об ошибке пула содержит адрес базы с паролем (было до этапа, отдано ревью безопасности).
- **Задача 7.** Быстрый путь отказывает и будущей эпохе во время незафиксированной смены; «сейчас так не бывает» в C49 доказано рассуждением; тесты задержки 1 с на непрогретом пуле.
- **Задача 8a.** Нет теста предела 60 с; задача `spawn_blocking` продолжает работу после таймаута; у `storage recount` нет сроков; тест пересчёта не проверяет `corrected_accounts`; устаревшая эпоха с плохой подписью — 400, а не 409.
- **Задача 8b.** Нет тестов блокировки или удаления аккаунта во время отправки; старые ответы 503 без `Retry-After`; `TimeoutBody` теряет `size_hint`; неверный комментарий `caddyBlock` в `cloud_init_test.go`; узкие окна времени в тестах.
- **Задача 9.** Чтение расхода после фиксации записи без блокировок: временная ошибка базы превращает принятую запись в 500 (повтор даёт `duplicate`); полоса около 282 Б между `>=` состояния и отказом `used + charge > hard`; два запроса настроек на горячем пути списка; нет теста точной границы мягкого предела.
- **Задача 10.** Строки, удалённые каскадом, не считаются; нет `UNIQUE` на `replaced_by_token_id`; рекомендательная блокировка уходит в пул, если снятие не удалось; ошибка одной таблицы пропускает остальные в этом проходе; запись в журнал раз в 60 с и при нуле удалённых; повторные локальные прогоны копят пользователей и упираются в предел бета-аккаунтов (CI берёт чистую базу).
- **Задача 11.** Заблокированный пользователь не может выйти по токену доступа; гонка проверки и отзыва при выходе (нет `AND revoked_at IS NULL`); тест приглашения берёт устройства SQL-запросом.
- **S1–S3.** Повторяющиеся SQL-фильтры размеров; фиксированные начальные значения пользователей в общей базе; нет проверки при запуске, что доля аккаунта вместе с самой большой страницей помещается в бюджет; малый непустой список стоит места 64 КиБ; запрос размера устройств пространства повторяет рекурсивный запрос; порядок блокировок `create_space` может дать взаимоблокировку с удалением того же аккаунта (500); `refresh_token_reuse` от выхода не отличить от повтора в `/auth/refresh`; отзыв по идентификатору из устаревшего списка сеансов выводит из аккаунта везде; ветка перевода счётчиков перед правилом удаления мертва; старые проверки пакета 64 КиБ недостижимы после проверки 8 КиБ.
- **Задача 12.** `OPERATION_STORAGE_OVERHEAD_BYTES` (192) переписан с сервера без теста-связки; нет теста, что удержанная правка входит в расход.
- **Задача 13.** Постоянные ошибки 400 `invalid_request` получают одну пересборку и текст о конфликте; другие отказы доходят до телефона непереведёнными, с текстом сервера до 64 КиБ (приоритет итоговой волны); тело ответа смены читается без предела размера; нет теста «удаление без снимков, затем приглашение с того же устройства» (приоритет итоговой волны); установка и снятие отметки в ядре теряют неизвестные поля метаданных; web не сверяет `key_epoch` ответа смены; уведомление о неудачном приглашении — «info», а не «error»; лишний запрос подготовки на каждое приглашение с телефона.
- **Задача 13A.** Исчерпанные повторы `server_busy` по каждому пространству — N × 10–14 с на проход; тела ошибок GET ограничены только общим сроком 710 с; потеря сети посреди тела считается обрывом; слабый тест охраны страницы; комментарий `session-flow.js` о 401 на выходе по cookie неточен.
- **Задача 14.** `read_checked` не проверяет, что запрос — GET; ожидание 30 с может пропустить последний опрос до истечения попытки; «30 дней» зашиты в трёх клиентах и в C58, хотя срок сервера настраивается; потерянная запись связки ключей считается «токена обновления не было»; у `native_http.rs` нет политики перенаправлений и у чтений нет предела тела — отдано ревью безопасности.
- **Задача 15.** Неудачное перечитывание после `edit_changed` снова спрашивает со старым числом и может зациклиться (без потери данных); `contains` вместо `startsWith`; ядро сравнивает число зависимых правок, а не саму цепочку (приоритет итоговой волны); хеш FRB не изменился со сменой сигнатуры и не защищает от устаревшей нативной библиотеки (в этап 3Б и ревью безопасности).
- **Задача 16.** Проверка Chromium внутри service worker обращается к настоящему `api.github.com`; Playwright загружается в начале `frontend-server.test.mjs`, и без браузеров падают все 13 тестов; Firefox и WebKit не доказывают изнутри service worker, что политика действует; `standDatabase.ts` блокирует процесс, где работают прокси обоих устройств; у прокси нет обработчика ошибки ответа сервера; `members.test.mjs` не может упасть; гонка `freePort`.
- **Задача 17.** Пустое утверждение «ничего не пишет» и проверка `onDestroy` регулярным выражением по исходнику.


### Финальная волна исправлений (9 декабря 2026)

По финальному ревью (I1, I2, обязательные мелочи) и ревью безопасности (S3C-1…6, 8, 10, 11, 12, C58); отчёт — `.superpowers/sdd/2026-12-07-stage-3-server/final-fix-report.md`.

- **Границы одной смены ключей (S3C-1, I1).** Сервер отвечает на них кодом 400 `rotation_too_large`; клиенты проверяют их до отправки (`crypto_core_lib::rotation_bounds`): удаление сразу идёт без снимков (причина отметки `too_large`), приглашение отказывает своим текстом; ответ сервера делает то же и никогда не считается конфликтом. Уведомление называет причину. C41, C57.
- **Текст сервера (S3C-4, I2).** Код ошибки принимается только в виде `^[a-z0-9_]{1,64}$` (ядро и web); телефон говорит общую фразу с кодом.
- **Чтения (S3C-3, S3C-5).** Предел 74 383 360 Б (одиночный предел ответа сервера) по `Content-Length` и по накопленному размеру; ответ смены ключей — 64 КиБ; перенаправления не выполняются. C34, C54.
- **Desktop.** Вход через браузер открывает только страницу `/app` этого входа по `https` (S3C-2), срок и темп опроса ограничены, код проверяется (S3C-8); неподтверждённый выход повторяется в памяти через 1, 2 и 5 минут (C58); фраза `space_limit_reached`.
- **Телефон.** Очередь неподтверждённых выходов до 8 сеансов (S3C-6).
- **Удаление правки** передаёт дайджест цепочки зависимых правок, а не их число (S3C-10), во всех трёх клиентах.
- **Web.** Service worker хранит переходы под одним ключом на страницу (S3C-11); ответ смены ключей сверяется с отправленной эпохой, а адресов с неотправленными правками называется не больше трёх (S3C-12).
- **Документы.** C34, C35, C41, C52, C54, C57, C58, C59 дополнены; SPEC (границы смены, проверка эпохи, причина отметки), README сервера (код `rotation_too_large`, предел чтения клиентов), комментарии `config.rs` (≈318 кбит/с); в спецификацию этапа 4 — доказательство «только отозвать», уведомление «описание не читается», предупреждение на 80 %, отправка части снимков, неизвестные поля метаданных; в этап 3Б — хеш FRB.

### Проверка (задача 18, шаг 3, локально)

Код `199817a` и документы этой задачи (`0aae247`), машина разработчика (Apple Silicon, macOS), PostgreSQL 18 и Valkey 9 в своих контейнерах Podman; две новые базы: одна для `cargo test --workspace` и затем замеров задачи 8a, другая для `bun run verify`. Каждая команда запускалась отдельно.

| Команда | Результат |
|---|---|
| `cargo fmt --all -- --check` | чисто |
| `cargo clippy --workspace --all-targets -- -D warnings` | без предупреждений по коду; только прежние предупреждения манифестов (`workspace.package`, неиспользуемые зависимости) |
| `cargo clippy -p crypto-core-lib --no-default-features --features web-runner --target wasm32-unknown-unknown -- -D warnings` (LLVM clang) | без предупреждений по коду |
| `cargo test --workspace` с PostgreSQL и Valkey | PASS: cloud-server 371 + 4 ignored, crypto-core-lib 323 + 1 ignored, 28, 2, 1, 2, kamori-desktop 122 |
| `cargo test -p crypto-core-lib --features frb` | PASS: 431 + 1 ignored, 28, 2, 1, 2 |
| Замеры задачи 8a (`--release --ignored --exact`, по одному запуску) | смена 10 000 × 2 621 Б — 0,82 с, один снимок 25 МиБ — 0,37 с, пиковый RSS 195,6 МиБ; записи: один писатель 551 в секунду, 16 писателей 2 250 в секунду |
| `bun run wasm:check` | PASS |
| Проверка FRB (`flutter_rust_bridge_codegen generate`, `cargo fmt -p crypto-core-lib`, `git status --porcelain`) | сгенерированные файлы совпадают |
| `bun run verify` с PostgreSQL и Valkey | PASS: lint 6 задач, test 6 задач (cloud-server 371, crypto-core-lib 431, Flutter, web 285 и 8, admin 4 и 2, desktop 54 + 2 skipped) |
| `bun run --cwd tests/acceptance check` | PASS |
| `bun run --cwd tests/acceptance engine` (Chromium, Firefox, WebKit) | PASS: 205, 2 skipped |
| `cd apps/kamori-mobile && flutter analyze && flutter test` | без замечаний; 301 тест |
| `cd infra && go test ./...` | PASS |

Не запускались локально (решение контроллера, см. «Итоги выполнения»): `bun run wasm:build`, `bun run acceptance:smoke`, `bash scripts/acceptance.sh web`, `bun run acceptance:full` — их проверяет CI PR 3.
