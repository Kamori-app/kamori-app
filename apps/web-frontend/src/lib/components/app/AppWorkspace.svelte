<script lang="ts">
    import { onDestroy, onMount } from "svelte";
    import { page as pageState } from "$app/state";
    import { toStore } from "svelte/store";
    const page = toStore(() => ({ url: pageState.url }));
    import { cloudApi, type SpaceMemberSummary } from "#lib/api/cloud.ts";
    import { decode, encode } from "@msgpack/msgpack";
    import { normalizeByteArray } from "#lib/binary.ts";
    import { tokenStore } from "#lib/auth/tokenStore.ts";
    import { refreshFailure, runWithAccessRefreshRetry } from "#lib/auth/session-flow.js";
    import { engineClient, RELOAD_TEXT, UNRESPONSIVE_TEXT, type EngineClient } from "#lib/engine/client.ts";
    import { accessTokenAnswers } from "#lib/engine/tokens.ts";
    import type {
        CachedSpace,
        EngineMethod,
        EngineMethods,
        RememberedSpace,
        SpaceStatus,
        SpaceSyncReport,
        StopReason,
    } from "#lib/engine/protocol.ts";
    import {
        applyCatalog,
        bootstrapEngine,
        callAgain,
        engineErrorText,
        RegisteredKeys,
        SubmitAttempts,
        catalogIsStale,
        replaceSpaces,
        saveAttempt,
        saveThenShow,
        trashEntry,
        viewItem,
        type EngineCatalog,
        type TrashEntry,
    } from "#lib/sync/engineSync.ts";
    import {
        currentEngine,
        nextEngineLifetime,
        setCurrentEngine,
    } from "#lib/sync/engineSession.ts";
    import {
        generateInviteCode,
        hashInviteCode,
        unwrapBytesWithInviteCode,
        unwrapCollectionKeyWithInviteCode,
        wrapBytesWithInviteCode,
        wrapCollectionKeyWithInviteCode,
    } from "#lib/inviteCodeCrypto.ts";
    import { appState, type SpaceEntry } from "#lib/stores/app.ts";
    import {
        accountScope,
        activeWebVaultScope,
        getActiveWebDevice,
        captureWebVaultLifetime,
        lockWebVault,
        commitLocalPimOperation,
        listQueuedOperationEnvelopes,
        loadMaterializedPimState,
        listQuarantinedOperationRecords,
        loadSpaceKey,
        quarantineOperationEnvelope,
        removeQuarantinedOperationEnvelope,
        removeQueuedOperationEnvelope,
        storeSpaceKey,
        storeMaterializedPimState,
        withActiveMasterKey,
    } from "#lib/cryptoVault.ts";
    import {
        decryptVaultBytes,
        encryptAccountMasterKeyForDevice,
        encryptVaultBytes,
        assignPimBranchGraph,
        openOperationEnvelope,
        materializePimOperation,
        sealOperationEnvelope,
        unwrapSpaceKeyFromAccountRecovery,
        unwrapSpaceKeyForDevice,
        verifyOperationEnvelope,
        wrapSpaceKeyForDevice,
        wrapSpaceKeyForAccountRecovery,
    } from "#lib/opaqueClient.ts";
    import {
        decodePimOperation,
        decodePimSnapshot,
        CURRENT_PIM_SCHEMA_VERSION,
        dateToIcalendarUtc,
        encodePimOperation,
        encodePimSnapshot,
        projectionFields,
        type MaterializedPimItem,
        type MaterializedOperationState,
        type PimOperationV1,
        type PimResourceKind,
        type PimValue,
        type PimSnapshotBranchV2,
        type PimSnapshotV2,
    } from "#lib/pim.ts";
    import Button from "#lib/components/ui/Button.svelte";
    import Card from "#lib/components/ui/Card.svelte";
    import Input from "#lib/components/ui/Input.svelte";
    import Modal from "#lib/components/ui/Modal.svelte";
    import TaskWorkspace from "#lib/components/app/TaskWorkspace.svelte";
    import CalendarWorkspace from "#lib/components/app/CalendarWorkspace.svelte";
    import ContactsWorkspace from "#lib/components/app/ContactsWorkspace.svelte";
    import TrashWorkspace from "#lib/components/app/TrashWorkspace.svelte";
    import { locale } from "#lib/i18n.ts";
    import { clearNotifications, notify } from "#lib/stores/notifications.ts";
    import {
        markSyncFailure,
        markSyncSuccess,
        markSyncing,
        registerManualSync,
        resetSyncState,
        setPendingOperations,
        syncState,
    } from "#lib/stores/sync.ts";

    const ruCopy: Record<string, string> = {
        "Confirm this code in your desktop app": "Сверьте этот код с кодом в приложении для компьютера",
        "Approve Desktop": "Подтвердить компьютер",
        "Dashboard": "Обзор", "Current user": "Текущий пользователь", "Not signed in": "Вход не выполнен",
        "Spaces": "Пространства", "Operation states on device": "Состояний операций на устройстве", "Last synced seq": "Последняя операция",
        "Syncing...": "Синхронизация…", "Sync Now": "Синхронизировать", "Space name": "Название пространства",
        "Create Space": "Создать пространство", "No spaces yet.": "Пространств пока нет.", "Approval required on another device": "Нужно подтверждение на другом устройстве",
        "Delete": "Удалить", "Trash · retained for 30 days": "Корзина · хранение 30 дней", "Restore": "Восстановить",
        "Tasks": "Задачи", "New task": "Новая задача", "Saving...": "Сохранение…", "Add Task": "Добавить задачу",
        "Completed": "Выполнено", "Open": "Открыто", "Reopen": "Вернуть", "Complete": "Выполнить", "No tasks on this device yet.": "На этом устройстве задач пока нет.",
        "Calendar": "Календарь", "Event title": "Название события", "Add Event": "Добавить событие", "No events on this device yet.": "На этом устройстве событий пока нет.",
        "Contacts": "Контакты", "Full name": "Полное имя", "Email": "Email", "Phone": "Телефон", "Add Contact": "Добавить контакт", "No contacts on this device yet.": "На этом устройстве контактов пока нет.",
        "Invite Codes": "Коды приглашений", "Generate": "Создать", "No spaces": "Нет пространств", "Read and Edit": "Чтение и Редактирование", "Read only": "Только Чтение",
        "Optional encrypted note for recipient": "Необязательная зашифрованная заметка получателю", "Generating...": "Создание…", "Generate Invite Code": "Создать код приглашения",
        "Redeem": "Принять", "Redeeming...": "Принимаем…", "Redeem Code": "Принять код", "Invite Note": "Заметка приглашения",
        "Delete Space": "Удалить пространство", "Cancel": "Отмена", "Move to Trash": "Переместить в корзину",
    };
    const t = (english: string) => $locale === "ru" ? (ruCopy[english] ?? english) : english;
    const localized = (english: string, russian: string) =>
        $locale === "ru" ? russian : english;

    export let view:
        | "today"
        | "tasks"
        | "calendar"
        | "contacts"
        | "spaces"
        | "trash"
        | "sharing" = "today";

    /** Persistent encrypted data-plane controller and focused routed views. */
    let collectionName = "";
    let selectedCollectionId = "";
    let selectedCollection: SpaceEntry | undefined;
    let canWriteSelectedCollection = false;
    let requestedSpaceId = "";
    let pimItems: MaterializedPimItem[] = [];
    let operationStates: MaterializedOperationState[] = [];
    let spaceMembers: Record<string, SpaceMemberSummary[]> = {};
    const signingKeysBySpace = new Map<string, Map<string, Uint8Array>>();
    let syncCursors: Record<string, number> = {};
    let trashedCollections: SpaceEntry[] = [];

    // The core engine: one tab of the account owns it, the others call it there.
    let engine: EngineClient | null = null;
    /** The keys the engine of this tab has registered, when this tab owns it. */
    const engineKeys = new RegisteredKeys();
    /** This tab's catalog as the engine takes it, once fetched in this unlock lifetime. */
    let engineCatalog: EngineCatalog | null = null;
    let catalogFetchedAt = 0;
    let deletedItems: TrashEntry[] = [];
    let visibleItems: MaterializedPimItem[] = [];
    let visibleDeletedItems: TrashEntry[] = [];
    /** Another tab owns the engine and has not taken this tab's calls for 10 s. */
    let engineUnresponsive = false;
    let syncTail: Promise<unknown> = Promise.resolve();
    let viewTail: Promise<unknown> = Promise.resolve();
    /** How often the owner tab syncs, and how old the catalog may get before it is fetched again. */
    const AUTO_SYNC_INTERVAL_MS = 30_000;
    const CATALOG_MAX_AGE_MS = 5 * 60_000;

    let inviteTtlMinutes = "60";
    let inviteRole: "editor" | "reader" = "editor";
    let inviteCodeIssued = "";
    let inviteCodeToRedeem = "";
    let inviteNotePlaintext = "";
    let inviteRedeemedNote = "";

    let loadingAction = "";
    let deviceAuthorizationCode = "";
    let dataPlaneTail: Promise<void> = Promise.resolve();
    let workspaceDestroyed = false;

    let deleteModalOpen = false;
    let pendingDeleteCollectionId = "";
    let collectionFormError = "";
    let suggestedPersonalSpace = false;
    let lastMetadataSyncAt = 0;
    let stopManualSyncRegistration = () => {};

    const textEncoder = new TextEncoder();
    const textDecoder = new TextDecoder();

    const inviteTtlOptions = [
        { value: 15, en: "15 minutes", ru: "15 минут" },
        { value: 30, en: "30 minutes", ru: "30 минут" },
        { value: 60, en: "1 hour", ru: "1 час" },
        { value: 180, en: "3 hours", ru: "3 часа" },
        { value: 720, en: "12 hours", ru: "12 часов" },
        { value: 1440, en: "24 hours", ru: "24 часа" },
        { value: 4320, en: "3 days", ru: "3 дня" },
        { value: 10080, en: "7 days", ru: "7 дней" },
    ];

    /**
     * Generates cryptographically strong random bytes in browser context.
     */
    const randomBytes = (length: number): Uint8Array => {
        const out = new Uint8Array(length);
        crypto.getRandomValues(out);
        return out;
    };

    const setLoading = (value: string) => {
        loadingAction = value;
    };

    const clearLoading = () => {
        loadingAction = "";
    };

    const captureWorkspaceLifetime = (): (() => boolean) => {
        const isVaultCurrent = captureWebVaultLifetime();
        const username = $appState.currentUsername;
        const endpoint = $appState.cloudBaseUrl;
        return () => !workspaceDestroyed && isVaultCurrent() &&
            $appState.currentUsername === username &&
            $appState.cloudBaseUrl === endpoint;
    };

    // A mounted workspace belongs to one unlock lifetime, including work that
    // has already entered the data-plane lock and is waiting on a response.
    let isWorkspaceCurrent = () => false;
    const requireWorkspaceCurrent = () => {
        if (!isWorkspaceCurrent()) {
            throw new Error("The workspace changed. Reopen the editor and try again.");
        }
    };
    async function inWorkspace<T>(operation: Promise<T>): Promise<T> {
        try {
            return await operation;
        } finally {
            // Also replace a late 401/error, so retry/catch paths cannot adopt
            // the next account or mistake stale work for recoverable input.
            requireWorkspaceCurrent();
        }
    }

    async function runDataPlaneExclusive<T>(
        operation: () => Promise<T>,
    ): Promise<T> {
        const isCurrent = captureWorkspaceLifetime();
        const requireCurrent = () => {
            if (!isCurrent()) {
                throw new Error("The workspace changed. Reopen the editor and try again.");
            }
        };
        const previous = dataPlaneTail;
        let release = () => {};
        dataPlaneTail = new Promise<void>((resolve) => {
            release = resolve;
        });
        await previous;
        const runWithCommittedState = async () => {
            requireWorkspaceCurrent();
            requireCurrent();
            // Another tab may have committed while this tab waited for the lock.
            // Rebase on its durable state before applying this user's operation.
            const materialized = await loadMaterializedPimState();
            requireCurrent();
            pimItems = materialized.items;
            operationStates = materialized.operations;
            syncCursors = materialized.cursors;
            return operation();
        };
        try {
            requireCurrent();
            if (navigator.locks) {
                return await navigator.locks.request(
                    "kamori-web-data-plane-v1",
                    runWithCommittedState,
                );
            }
            return await runWithCommittedState();
        } finally {
            release();
        }
    }

    const setNotice = (
        notice: string,
        options: Parameters<typeof notify>[1] = {},
    ) => {
        if (!isWorkspaceCurrent()) return;
        notify(notice, { source: localized("Web app", "Веб-приложение"), ...options });
    };

    const clearDeviceAuthorizationQuery = () => {
        const url = new URL(window.location.href);
        url.searchParams.delete("device_code");
        window.history.replaceState({}, "", url);
        deviceAuthorizationCode = "";
    };

    const approveDeviceAuthorization = async () => {
        if (!deviceAuthorizationCode) return;
        setLoading("device-authorization");
        try {
            const challenge = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.inspectDeviceAuthorization(
                    $appState.cloudBaseUrl,
                    deviceAuthorizationCode,
                    accessToken,
                ),
            ));
            const recipientKey = normalizeByteArray(
                challenge.hpke_public_key,
                32,
                "Desktop authorization public key",
            );
            const encryptedMasterKeyPackage = await inWorkspace(withActiveMasterKey(
                (masterKey) =>
                    encryptAccountMasterKeyForDevice(
                        masterKey,
                        recipientKey,
                        challenge.flow_id,
                    ),
            ));
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.approveDeviceAuthorization(
                    $appState.cloudBaseUrl,
                    deviceAuthorizationCode,
                    encryptedMasterKeyPackage,
                    accessToken,
                ),
            ));
            setNotice(localized(
                "Desktop sign-in approved. You may return to Kamori Desktop.",
                "Вход на компьютере подтверждён. Вернитесь в Kamori Desktop.",
            ));
            clearDeviceAuthorizationQuery();
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Desktop authorization failed", "Не удалось подтвердить вход на компьютере")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    const withAccessToken = (): string => {
        const token = tokenStore.getAccessToken();
        if (!token) {
            throw new Error(localized("Sign in first.", "Сначала войдите."));
        }
        return token;
    };

    const persistRotatedAccessToken = (accessToken: string) => {
        requireWorkspaceCurrent();
        tokenStore.setAccessToken(accessToken);
        appState.update((state) => ({
            ...state,
            accessToken,
        }));
    };

    async function withAccessRetry<T>(
        operation: (accessToken: string) => Promise<T>,
    ): Promise<T> {
        requireWorkspaceCurrent();
        return runWithAccessRefreshRetry({
            getAccessToken: withAccessToken,
            operation: (accessToken: string) => inWorkspace(operation(accessToken)),
            refresh: () => {
                requireWorkspaceCurrent();
                return inWorkspace(cloudApi.refresh($appState.cloudBaseUrl));
            },
            onAccessTokenRotated: persistRotatedAccessToken,
            onRefreshUnauthorized: () => {
                requireWorkspaceCurrent();
                tokenStore.clear();
                appState.update((state) => ({
                    ...state,
                    accessToken: null,
                    totpContinuationToken: null,
                }));
            },
        });
    }

    /**
     * Creates local-only collection entry with generated 32-byte CMK.
     */
    const createCollection = async () => {
        const name = collectionName.trim();
        if (!name) {
            collectionFormError = localized(
                "Space name is required.",
                "Введите название пространства.",
            );
            return;
        }

        collectionFormError = "";
        setLoading("space-create");
        try {
            const spaceId = crypto.randomUUID();
            const spaceKey = randomBytes(32);
            const device = getActiveWebDevice();
            const encryptedKeyPackage = encode(
                await inWorkspace(wrapSpaceKeyForDevice(
                    spaceKey,
                    device.identity.hpke_public_key,
                )),
            );
            const encryptedMetadata = await inWorkspace(encryptVaultBytes(
                spaceKey,
                encode({ version: 1, kind: "pim", name }),
            ));
            const encryptedRecoveryKeyPackage = await inWorkspace(withActiveMasterKey(
                async (masterKey) =>
                    encode(await inWorkspace(wrapSpaceKeyForAccountRecovery(masterKey, spaceKey))),
            ));
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.createSpace(
                    $appState.cloudBaseUrl,
                    {
                        space_id: spaceId,
                        encrypted_metadata: encryptedMetadata,
                        device_key_packages: [
                            {
                                device_id: device.deviceId,
                                key_epoch: 1,
                                encrypted_key_package: encryptedKeyPackage,
                            },
                        ],
                        encrypted_recovery_key_package:
                            encryptedRecoveryKeyPackage,
                    },
                    accessToken,
                ),
            ));
            await inWorkspace(storeSpaceKey(spaceId, 1, spaceKey));
            spacesVersion += 1;
            markCatalogStale();
            await inWorkspace(registerNewSpace({
                spaceId,
                name,
                keyEpoch: 1,
                key: spaceKey,
                syncStartSeq: "0",
                readOnly: false,
            }));
            const entry: SpaceEntry = {
                id: spaceId,
                name,
                keyAvailable: true,
                keyEpoch: 1,
                role: "owner",
                syncedItems: 0,
            };

            appState.update((state) => ({
                ...state,
                collections: [...state.collections, entry],
            }));
            notify(
                localized(
                    `Space "${name}" created.`,
                    `Пространство «${name}» создано.`,
                ),
                { kind: "success", source: localized("Spaces", "Пространства") },
            );

            selectedCollectionId = entry.id;
            collectionName = "";
            spacesChangedHere();
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            collectionFormError = `${localized("Space creation failed", "Не удалось создать пространство")}: ${message}`;
            setNotice(collectionFormError, {
                kind: "error",
                source: localized("Spaces", "Пространства"),
            });
        } finally {
            clearLoading();
        }
    };

    const reconcilePimStream = async (
        spaceId: string,
        logicalResourceId: string,
        kind: PimResourceKind,
    ): Promise<void> => {
        const streamStates = operationStates.filter(
            (state) =>
                state.spaceId === spaceId &&
                state.logicalResourceId === logicalResourceId &&
                state.kind === kind,
        );
        const assignments = await inWorkspace(assignPimBranchGraph(
            logicalResourceId,
            streamStates.map((state) => ({
                operation_id: state.clientOpId,
                parent_operation_id: state.parentOperationId ?? null,
                seed_projection_resource_id: state.seedProjectionId ?? null,
            })),
        ));
        const byId = new Map(
            assignments.map((assignment) => [assignment.operation_id, assignment]),
        );
        const hasConflict = assignments.filter((assignment) => assignment.head).length > 1;
        operationStates = operationStates.map((state) => {
            if (
                state.spaceId !== spaceId ||
                state.logicalResourceId !== logicalResourceId ||
                state.kind !== kind
            ) {
                return state;
            }
            const assignment = byId.get(state.clientOpId);
            if (!assignment) throw new Error("PIM branch assignment is incomplete.");
            return { ...state, projectionId: assignment.projection_resource_id };
        });
        pimItems = pimItems.filter(
            (item) =>
                item.spaceId !== spaceId ||
                item.resourceId !== logicalResourceId ||
                item.kind !== kind,
        );
        for (const state of operationStates) {
            const assignment = byId.get(state.clientOpId);
            if (
                state.spaceId !== spaceId ||
                state.logicalResourceId !== logicalResourceId ||
                state.kind !== kind ||
                !assignment?.head ||
                state.deleted
            ) {
                continue;
            }
            pimItems = [
                ...pimItems,
                {
                    spaceId,
                    resourceId: logicalResourceId,
                    projectionId: assignment.projection_resource_id,
                    kind,
                    title: state.title,
                    completed: state.completed,
                    fields: state.fields,
                    headOperationId: state.clientOpId,
                    conflict: hasConflict,
                },
            ];
        }
    };

    const applyPimOperation = async (
        spaceId: string,
        streamId: string,
        clientOpId: string,
        operation: PimOperationV1,
        spaceSeq = 0,
    ): Promise<void> => {
        if (operation.resource_id !== streamId) {
            throw new Error("PIM operation stream does not match its resource.");
        }
        const existingOperation = operationStates.find(
            (state) =>
                state.spaceId === spaceId && state.clientOpId === clientOpId,
        );
        if (existingOperation) {
            if (spaceSeq > existingOperation.spaceSeq) {
                operationStates = operationStates.map((state) =>
                    state.spaceId === spaceId && state.clientOpId === clientOpId
                        ? { ...state, spaceSeq }
                        : state,
                );
            }
            return;
        }
        const parent = operation.dependencies.length === 0
            ? undefined
            : operationStates.find(
                  (state) =>
                      state.clientOpId === operation.dependencies[0] &&
                      state.spaceId === spaceId &&
                      state.logicalResourceId === operation.resource_id &&
                      state.kind === operation.resource_kind,
              );
        if (operation.dependencies.length > 0 && !parent) {
            throw new Error("PIM operation dependency is missing.");
        }
        if (operation.operation === "delete") {
            operationStates = [
                ...operationStates,
                {
                    spaceId,
                    clientOpId,
                    spaceSeq,
                    logicalResourceId: operation.resource_id,
                    projectionId: operation.resource_id,
                    parentOperationId: operation.dependencies[0],
                    kind: operation.resource_kind,
                    title: parent?.title ?? "",
                    completed: parent?.completed ?? false,
                    fields: parent?.fields ?? {},
                    deleted: true,
                    materializedProjection: "",
                },
            ];
            await inWorkspace(reconcilePimStream(
                spaceId,
                operation.resource_id,
                operation.resource_kind,
            ));
            return;
        }
        const materializedProjection = await inWorkspace(materializePimOperation(
            operation,
            parent?.materializedProjection || undefined,
        ));
        const titleValue = operation.fields.title;
        const completedValue = operation.fields.completed;
        const projectedFields = projectionFields(
            materializedProjection,
            operation.resource_kind,
        );
        const fields = {
            ...(parent?.fields ?? {}),
            ...projectedFields,
            ...operation.fields,
        };
        const projectedTitle = projectedFields.title;
        const projectedCompleted = projectedFields.completed;
        const title =
                titleValue?.type === "text"
                    ? titleValue.value
                    : projectedTitle?.type === "text"
                      ? projectedTitle.value
                      : (parent?.title ?? "Untitled");
        const completed =
                completedValue?.type === "boolean"
                    ? completedValue.value
                    : projectedCompleted?.type === "boolean"
                      ? projectedCompleted.value
                      : (parent?.completed ?? false);
        operationStates = [
            ...operationStates,
            {
                spaceId,
                clientOpId,
                spaceSeq,
                logicalResourceId: operation.resource_id,
                projectionId: operation.resource_id,
                parentOperationId: operation.dependencies[0],
                kind: operation.resource_kind,
                title,
                completed,
                fields,
                deleted: false,
                materializedProjection,
            },
        ];
        await inWorkspace(reconcilePimStream(
            spaceId,
            operation.resource_id,
            operation.resource_kind,
        ));
    };

    const applyPimSnapshot = async (
        spaceId: string,
        streamId: string,
        snapshot: PimSnapshotV2,
        transportSeq?: number,
    ): Promise<void> => {
        if (snapshot.resource_id !== streamId) {
            throw new Error("PIM snapshot stream does not match its resource.");
        }
        if (
            transportSeq !== undefined &&
            snapshot.covers_through_space_seq > transportSeq
        ) {
            throw new Error("PIM snapshot claims data beyond its transport position.");
        }
        for (const branch of snapshot.branches) {
            const existingIndex = operationStates.findIndex(
                (state) =>
                    state.spaceId === spaceId &&
                    state.clientOpId === branch.head_operation_id,
            );
            if (existingIndex >= 0) {
                operationStates = operationStates.map((state, index) =>
                    index === existingIndex
                        ? {
                              ...state,
                              spaceSeq: Math.max(
                                  state.spaceSeq,
                                  snapshot.covers_through_space_seq,
                              ),
                          }
                        : state,
                );
                continue;
            }
            const hasNewerProjection = operationStates.some(
                (state) =>
                    state.spaceId === spaceId &&
                    state.logicalResourceId === snapshot.resource_id &&
                    state.projectionId === branch.projection_resource_id &&
                    (state.spaceSeq === 0 ||
                        state.spaceSeq > snapshot.covers_through_space_seq),
            );
            if (hasNewerProjection) continue;

            const projection = branch.deleted
                ? ""
                : new TextDecoder("utf-8", { fatal: true }).decode(
                      branch.materialized_projection,
                  );
            const fields = branch.deleted
                ? {}
                : projectionFields(projection, snapshot.resource_kind);
            const title =
                fields.title?.type === "text"
                    ? fields.title.value
                    : "Untitled";
            const completed =
                fields.completed?.type === "boolean"
                    ? fields.completed.value
                    : false;
            operationStates = [
                ...operationStates,
                {
                    spaceId,
                    clientOpId: branch.head_operation_id,
                    spaceSeq: snapshot.covers_through_space_seq,
                    logicalResourceId: snapshot.resource_id,
                    projectionId: branch.projection_resource_id,
                    seedProjectionId: branch.projection_resource_id,
                    kind: snapshot.resource_kind,
                    title: branch.deleted ? "" : title,
                    completed: branch.deleted ? false : completed,
                    fields: branch.deleted ? {} : fields,
                    deleted: branch.deleted,
                    materializedProjection: projection,
                },
            ];
        }
        await inWorkspace(reconcilePimStream(
            spaceId,
            snapshot.resource_id,
            snapshot.resource_kind,
        ));
    };

    const retryUnresolvedPimOperations = async (
        spaceId: string,
        signingKeys: Map<string, Uint8Array>,
    ): Promise<number> => {
        let applied = 0;
        while (true) {
            const pending = (await inWorkspace(listQuarantinedOperationRecords(spaceId)))
                .filter((record) => record.reason_code === "unresolved_pim_graph")
                .sort((left, right) => left.space_seq - right.space_seq);
            if (pending.length === 0) return applied;
            let madeProgress = false;
            for (const record of pending) {
                const envelope = record.envelope;
                const signingKey = signingKeys.get(envelope.author_device_id);
                const operationKey = await inWorkspace(loadSpaceKey(spaceId, envelope.key_epoch));
                if (!signingKey || !operationKey || envelope.envelope_kind !== "operation") {
                    continue;
                }
                try {
                    await inWorkspace(verifyOperationEnvelope(envelope, signingKey));
                    const operation = decodePimOperation(
                        await inWorkspace(openOperationEnvelope(envelope, operationKey)),
                    );
                    if (operation.resource_id !== envelope.stream_id) continue;
                    await inWorkspace(applyPimOperation(
                        spaceId,
                        envelope.stream_id,
                        envelope.client_op_id,
                        operation,
                        record.space_seq,
                    ));
                    await inWorkspace(removeQuarantinedOperationEnvelope(
                        spaceId,
                        envelope.client_op_id,
                    ));
                    applied += 1;
                    madeProgress = true;
                } catch {
                    requireWorkspaceCurrent();
                    // The graph may still be incomplete. A future page or sync
                    // retries the encrypted, authenticated envelope.
                }
            }
            if (!madeProgress) return applied;
        }
    };

    const loadSigningKeys = async (
        spaceId: string,
        refresh = false,
    ): Promise<Map<string, Uint8Array>> => {
        const cached = signingKeysBySpace.get(spaceId);
        if (cached && !refresh) return cached;
        const directory = await inWorkspace(withAccessRetry((accessToken) =>
            cloudApi.listSpaceDevices(
                $appState.cloudBaseUrl,
                spaceId,
                accessToken,
            ),
        ));
        const signingKeys = new Map(
            directory.devices.map((item) => [
                item.device_id,
                item.signing_public_key,
            ]),
        );
        signingKeysBySpace.set(spaceId, signingKeys);
        return signingKeys;
    };

    /** Pulls only the signed operation delta for one already-unlocked space. */
    const syncSpaceOperations = async (
        spaceId: string,
        minimumCursor = 0,
        refreshSigningKeys = false,
    ): Promise<number> => {
        let signingKeys = await inWorkspace(loadSigningKeys(spaceId, refreshSigningKeys));
        await inWorkspace(retryUnresolvedPimOperations(spaceId, signingKeys));
        let cursor = Math.max(syncCursors[spaceId] ?? 0, minimumCursor);
        if ((syncCursors[spaceId] ?? 0) < cursor) {
            syncCursors = { ...syncCursors, [spaceId]: cursor };
        }
        let synced = 0;
        while (true) {
            const page = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.listOperations(
                    $appState.cloudBaseUrl,
                    spaceId,
                    cursor,
                    accessToken,
                ),
            ));
            for (const stored of page.operations) {
                let signingKey = signingKeys.get(
                    stored.envelope.author_device_id,
                );
                if (!signingKey) {
                    signingKeys = await inWorkspace(loadSigningKeys(spaceId, true));
                    signingKey = signingKeys.get(stored.envelope.author_device_id);
                    if (!signingKey) {
                        throw new Error(
                            `Missing author key for operation ${stored.envelope.client_op_id}`,
                        );
                    }
                }
                await inWorkspace(verifyOperationEnvelope(stored.envelope, signingKey));
                const operationKey = await inWorkspace(loadSpaceKey(
                    spaceId,
                    stored.envelope.key_epoch,
                ));
                if (!operationKey) {
                    throw new Error(
                        `Missing key epoch ${stored.envelope.key_epoch} for operation ${stored.envelope.client_op_id}`,
                    );
                }
                let plaintext: Uint8Array;
                try {
                    plaintext = await inWorkspace(openOperationEnvelope(
                        stored.envelope,
                        operationKey,
                    ));
                } catch {
                    requireWorkspaceCurrent();
                    await inWorkspace(quarantineOperationEnvelope(
                        stored.envelope,
                        stored.space_seq,
                        "invalid_ciphertext",
                    ));
                    continue;
                }
                if (stored.envelope.envelope_kind === "operation") {
                    let operation: PimOperationV1;
                    try {
                        operation = decodePimOperation(plaintext);
                        if (operation.resource_id !== stored.envelope.stream_id) {
                            throw new Error("stream mismatch");
                        }
                    } catch {
                        requireWorkspaceCurrent();
                        await inWorkspace(quarantineOperationEnvelope(
                            stored.envelope,
                            stored.space_seq,
                            "invalid_operation",
                        ));
                        continue;
                    }
                    try {
                        await inWorkspace(applyPimOperation(
                            spaceId,
                            stored.envelope.stream_id,
                            stored.envelope.client_op_id,
                            operation,
                            stored.space_seq,
                        ));
                    } catch {
                        requireWorkspaceCurrent();
                        await inWorkspace(quarantineOperationEnvelope(
                            stored.envelope,
                            stored.space_seq,
                            "unresolved_pim_graph",
                        ));
                        continue;
                    }
                } else if (stored.envelope.envelope_kind === "snapshot") {
                    let snapshot: PimSnapshotV2;
                    try {
                        snapshot = decodePimSnapshot(plaintext);
                        if (
                            snapshot.resource_id !== stored.envelope.stream_id ||
                            snapshot.covers_through_space_seq > stored.space_seq
                        ) {
                            throw new Error("snapshot context mismatch");
                        }
                    } catch {
                        requireWorkspaceCurrent();
                        await inWorkspace(quarantineOperationEnvelope(
                            stored.envelope,
                            stored.space_seq,
                            "invalid_snapshot",
                        ));
                        continue;
                    }
                    await inWorkspace(applyPimSnapshot(
                        spaceId,
                        stored.envelope.stream_id,
                        snapshot,
                        stored.space_seq,
                    ));
                } else {
                    throw new Error("Unsupported mandatory key-control envelope.");
                }
            }
            await inWorkspace(retryUnresolvedPimOperations(spaceId, signingKeys));
            synced += page.operations.length;
            if (page.next_cursor <= cursor) break;
            cursor = page.next_cursor;
            syncCursors = { ...syncCursors, [spaceId]: cursor };
            await inWorkspace(storeMaterializedPimState(
                pimItems,
                operationStates,
                syncCursors,
            ));
            if (page.operations.length === 0) break;
        }
        return synced;
    };

    const flushOutbox = async (): Promise<number> => {
        const queued = await inWorkspace(listQueuedOperationEnvelopes());
        let flushed = 0;
        for (const envelope of queued) {
            try {
                const appended = await inWorkspace(withAccessRetry((accessToken) =>
                    cloudApi.appendOperation(
                        $appState.cloudBaseUrl,
                        envelope,
                        accessToken,
                    ),
                ));
                operationStates = operationStates.map((state) =>
                    state.spaceId === envelope.space_id &&
                    state.clientOpId === envelope.client_op_id
                        ? {
                              ...state,
                              spaceSeq: Math.max(
                                  state.spaceSeq,
                                  appended.space_seq,
                              ),
                          }
                        : state,
                );
                await inWorkspace(storeMaterializedPimState(
                    pimItems,
                    operationStates,
                    syncCursors,
                ));
                await inWorkspace(removeQueuedOperationEnvelope(
                    envelope.space_id,
                    envelope.client_op_id,
                ));
                flushed += 1;
            } catch {
                requireWorkspaceCurrent();
                break;
            }
        }
        return flushed;
    };

    const commitPimOperation = async (
        operation: PimOperationV1,
    ): Promise<boolean> => runDataPlaneExclusive(async () => {
        const collection = $appState.collections.find(
            (item) => item.id === selectedCollectionId,
        );
        if (!collection) {
            throw new Error(localized("Choose a collection first.", "Сначала выберите пространство."));
        }
        if (collection.role === "reader") {
            throw new Error(localized(
                "Reader access does not allow changes.",
                "Доступ только для чтения не разрешает изменения.",
            ));
        }
        const spaceKey = await inWorkspace(loadSpaceKey(collection.id, collection.keyEpoch));
        if (!spaceKey) {
            throw new Error(
                "This device has no key for the selected collection.",
            );
        }
        const device = getActiveWebDevice();
        if (operation.operation === "upsert") {
            const parent = operation.dependencies.length === 0
                ? undefined
                : operationStates.find(
                      (state) =>
                          state.spaceId === collection.id &&
                          state.clientOpId === operation.dependencies[0] &&
                          state.logicalResourceId === operation.resource_id &&
                          state.kind === operation.resource_kind,
                  );
            if (operation.dependencies.length > 0 && !parent) {
                throw new Error("PIM operation dependency is missing.");
            }
            await inWorkspace(materializePimOperation(
                operation,
                parent?.materializedProjection || undefined,
            ));
        }
        const clientOpId = crypto.randomUUID();
        const envelope = await inWorkspace(sealOperationEnvelope({
            spaceId: collection.id,
            streamId: operation.resource_id,
            clientOpId,
            authorDeviceId: device.deviceId,
            keyEpoch: collection.keyEpoch,
            envelopeKind: "operation",
            plaintext: encodePimOperation(operation),
            spaceKey,
            signingPrivateKey: device.identity.signing_private_key,
        }));
        const previousItems = pimItems;
        const previousOperations = operationStates;
        try {
            await inWorkspace(applyPimOperation(
                collection.id,
                operation.resource_id,
                clientOpId,
                operation,
            ));
            await inWorkspace(commitLocalPimOperation(
                envelope,
                pimItems,
                operationStates,
                syncCursors,
            ));
        } catch (error) {
            pimItems = previousItems;
            operationStates = previousOperations;
            throw error;
        }
        const flushed = (await inWorkspace(flushOutbox())) > 0;
        const pending = (await inWorkspace(listQueuedOperationEnvelopes())).length;
        setPendingOperations(pending);
        return flushed;
    });

    const makeUpsert = (
        kind: PimResourceKind,
        resourceId: string,
        fields: Record<string, PimValue>,
        dependencies: string[] = [],
    ): PimOperationV1 => ({
        operation: "upsert",
        schema_version: CURRENT_PIM_SCHEMA_VERSION,
        resource_kind: kind,
        resource_id: resourceId,
        dependencies,
        fields,
        raw_projection: new Uint8Array(),
    });

    const pimValuesEqual = (
        left: PimValue | undefined,
        right: PimValue,
    ): boolean => {
        if (right.type === "null") return left === undefined || left.type === "null";
        if (!left || left.type !== right.type) return false;
        if (left.type === "bytes" && right.type === "bytes") {
            return left.value.length === right.value.length &&
                left.value.every((value, index) => value === right.value[index]);
        }
        if (left.type === "record" && right.type === "record") {
            const leftEntries = Object.entries(left.value).sort();
            const rightEntries = Object.entries(right.value).sort();
            return JSON.stringify(leftEntries) === JSON.stringify(rightEntries);
        }
        if (left.type === "records" && right.type === "records") {
            return JSON.stringify(left.value.map((entry) => Object.entries(entry).sort())) ===
                JSON.stringify(right.value.map((entry) => Object.entries(entry).sort()));
        }
        return JSON.stringify(left.value) === JSON.stringify(right.value);
    };

    /** The space a save goes to, if this account may write to it; the core does not check roles of its own saves. */
    const requireWritable = (spaceId: string): SpaceEntry => {
        const collection = $appState.collections.find((item) => item.id === spaceId);
        if (!collection) {
            throw new Error(localized("Choose a collection first.", "Сначала выберите пространство."));
        }
        if (collection.role === "reader") {
            throw new Error(localized(
                "Reader access does not allow changes.",
                "Доступ только для чтения не разрешает изменения.",
            ));
        }
        if (!collection.keyAvailable) {
            throw new Error("This device has no key for the selected collection.");
        }
        return collection;
    };

    /**
     * Sends the queued edits in the background, after a save has ended with its
     * local write, and says whether this space's edits reached the server.
     */
    const sendInBackground = (spaceId: string, announce: boolean) => {
        const queued = () => {
            if (announce) {
                setNotice(localized(
                    "Changes saved to the encrypted offline outbox.",
                    "Изменения сохранены в зашифрованной офлайн-очереди.",
                ));
            }
        };
        if (!navigator.onLine) {
            queued();
            return;
        }
        void (async () => {
            try {
                await engineCall("sendPending", []);
                const statuses = await engineCall("spaceStatuses", []);
                showStatuses(statuses);
                const status = statuses.find((entry) => entry.spaceId === spaceId);
                if (status && status.pending === 0) {
                    if (announce) {
                        setNotice(localized(
                            "Changes encrypted and synced.",
                            "Изменения зашифрованы и синхронизированы.",
                        ));
                    }
                } else {
                    queued();
                }
            } catch {
                if (isWorkspaceCurrent()) queued();
            }
        })();
    };

    /** The operation id of each submit attempt, until it succeeds. */
    const submitAttempts = new SubmitAttempts();

    /**
     * Writes through the engine, then reads the space's items again. The save is its
     * write: a failed re-read does not fail it (`changed` reads the items again).
     */
    const writeThenShow = <T,>(spaceId: string, write: () => Promise<T>): Promise<T> =>
        saveThenShow(write, () => inWorkspace(loadView([spaceId])), (error) => {
            console.warn("Kamori could not read the view again after a save", error);
        });

    const savePimItem = async (
        kind: PimResourceKind,
        item: MaterializedPimItem | undefined,
        requestedFields: Record<string, PimValue>,
        editorAttempt?: string,
    ) => {
        if (item) selectedCollectionId = item.spaceId;
        const spaceId = item?.spaceId ?? selectedCollectionId;
        // One per opening of the editor: a submit again after any failure repeats the
        // first call, which the engine answers with what it wrote, if it wrote it.
        const attempt = `save:${editorAttempt ?? crypto.randomUUID()}`;
        setLoading("pim-save");
        try {
            requireWritable(spaceId);
            const fields = item
                ? Object.fromEntries(
                      Object.entries(requestedFields).filter(
                          ([name, value]) => !pimValuesEqual(item.fields[name], value),
                      ),
                  )
                : { ...requestedFields };
            if (kind !== "contact") {
                fields.dtstamp = {
                    type: "text",
                    value: dateToIcalendarUtc(new Date()),
                };
            }
            // A resubmit repeats the first call; fields changed since go on top of it.
            await writeThenShow(spaceId, () => saveAttempt(
                submitAttempts,
                attempt,
                {
                    itemId: item?.resourceId,
                    kind,
                    projectionId: item?.projectionId,
                    expectedHeadOperationId: item?.headOperationId,
                    fields,
                },
                (edit, clientOpId) => engineCall("upsertItem", [spaceId, edit, clientOpId]),
                { ...requestedFields, ...(fields.dtstamp ? { dtstamp: fields.dtstamp } : {}) },
            ));
        } catch (error) {
            const message = engineErrorText(error, $locale);
            setNotice(message, { kind: "error", source: localized("Editor", "Редактор") });
            // The editor stays open and shows the message.
            throw error instanceof Error ? error : new Error(message);
        } finally {
            clearLoading();
        }
        // The save is its local write: from here on it has succeeded, and an error of
        // an earlier attempt of it no longer holds.
        submitAttempts.settled(attempt);
        clearNotifications(localized("Editor", "Редактор"));
        sendInBackground(spaceId, true);
    };

    const setTaskCompleted = async (
        item: MaterializedPimItem,
        completed: boolean,
    ) => {
        selectedCollectionId = item.spaceId;
        // The same change of the same version is the same attempt until it succeeds.
        const attempt = `complete:${item.spaceId}:${item.projectionId}:${item.headOperationId}:${completed}`;
        const clientOpId = submitAttempts.idFor(attempt);
        setLoading(`task-${item.resourceId}`);
        try {
            requireWritable(item.spaceId);
            await writeThenShow(item.spaceId, () => engineCall("upsertItem", [
                item.spaceId,
                {
                    itemId: item.resourceId,
                    kind: "task",
                    projectionId: item.projectionId,
                    expectedHeadOperationId: item.headOperationId,
                    fields: {
                        completed: { type: "boolean", value: completed },
                        completed_at: completed
                            ? { type: "text", value: dateToIcalendarUtc(new Date()) }
                            : { type: "null" },
                        dtstamp: { type: "text", value: dateToIcalendarUtc(new Date()) },
                    },
                },
                clientOpId,
            ]));
            submitAttempts.settled(attempt);
            sendInBackground(item.spaceId, false);
            setNotice(completed
                ? localized("Task completed.", "Задача выполнена.")
                : localized("Task reopened.", "Задача снова открыта."));
        } catch (error) {
            setNotice(`${localized("Task update failed", "Не удалось обновить задачу")}: ${engineErrorText(error, $locale)}`);
        } finally {
            clearLoading();
        }
    };

    const deletePimItem = async (item: MaterializedPimItem) => {
        selectedCollectionId = item.spaceId;
        const attempt = `delete:${item.spaceId}:${item.projectionId}:${item.headOperationId}`;
        const clientOpId = submitAttempts.idFor(attempt);
        setLoading(`delete-${item.resourceId}`);
        try {
            requireWritable(item.spaceId);
            await writeThenShow(item.spaceId, () => engineCall("deleteItem", [
                item.spaceId,
                {
                    itemId: item.resourceId,
                    kind: item.kind,
                    projectionId: item.projectionId,
                    expectedHeadOperationId: item.headOperationId,
                },
                clientOpId,
            ]));
            submitAttempts.settled(attempt);
            sendInBackground(item.spaceId, false);
            setNotice(localized(
                "Item moved to Trash. You can restore it from the Trash section.",
                "Элемент перемещён в корзину. Его можно восстановить в разделе «Корзина».",
            ));
        } catch (error) {
            setNotice(`${localized("Delete failed", "Не удалось удалить")}: ${engineErrorText(error, $locale)}`);
        } finally {
            clearLoading();
        }
    };

    const restorePimItem = async (item: TrashEntry) => {
        selectedCollectionId = item.spaceId;
        const attempt = `restore:${item.spaceId}:${item.tombstoneOperationId}`;
        const clientOpId = submitAttempts.idFor(attempt);
        setLoading(`restore-${item.tombstoneOperationId}`);
        try {
            requireWritable(item.spaceId);
            await writeThenShow(item.spaceId, () =>
                engineCall("restoreItem", [item.spaceId, item.tombstoneOperationId, clientOpId]),
            );
            submitAttempts.settled(attempt);
            sendInBackground(item.spaceId, false);
            notify(
                localized(
                    "Item restored from Trash.",
                    "Элемент восстановлен из корзины.",
                ),
                {
                    kind: "success",
                    source: localized("Trash", "Корзина"),
                },
            );
        } catch (error) {
            setNotice(
                `${localized("Restore failed", "Не удалось восстановить")}: ${engineErrorText(error, $locale)}`,
                {
                    kind: "error",
                    source: localized("Trash", "Корзина"),
                },
            );
        } finally {
            clearLoading();
        }
    };

    const requestCollectionDelete = (collectionId: string) => {
        pendingDeleteCollectionId = collectionId;
        deleteModalOpen = true;
    };

    const deleteCollection = async () => {
        if (!pendingDeleteCollectionId) {
            return;
        }
        const collectionId = pendingDeleteCollectionId;
        setLoading("space-delete");
        try {
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.moveSpaceToTrash(
                    $appState.cloudBaseUrl,
                    collectionId,
                    accessToken,
                ),
            ));
            const removed = $appState.collections.find(
                (item) => item.id === collectionId,
            );
            appState.update((state) => ({
                ...state,
                collections: state.collections.filter(
                    (item) => item.id !== collectionId,
                ),
            }));
            notify(
                localized(
                    "Space moved to trash for 30 days.",
                    "Пространство перемещено в корзину на 30 дней.",
                ),
                { kind: "success", source: localized("Spaces", "Пространства") },
            );
            if (removed) {
                trashedCollections = [removed, ...trashedCollections];
            }
            // The owner fetches its catalog again: the engine forgets the key, and the
            // space's unsent edits stay held.
            spacesChangedHere();
            if (selectedCollectionId === collectionId) {
                selectedCollectionId = "";
            }
            pendingDeleteCollectionId = "";
            deleteModalOpen = false;
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Space deletion failed", "Не удалось удалить пространство")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    const restoreCollection = async (collectionId: string) => {
        setLoading(`space-restore-${collectionId}`);
        try {
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.restoreSpace(
                    $appState.cloudBaseUrl,
                    collectionId,
                    accessToken,
                ),
            ));
            trashedCollections = trashedCollections.filter(
                (item) => item.id !== collectionId,
            );
            setNotice(localized(
                "Space restored. Syncing its encrypted history...",
                "Пространство восстановлено. Синхронизируем зашифрованную историю…",
            ));
            spacesVersion += 1;
            markCatalogStale();
            engine?.catalogChanged();
            await inWorkspace(syncNow());
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Space restore failed", "Не удалось восстановить пространство")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    interface SyncRunOptions {
        announce?: boolean;
        showLoading?: boolean;
    }

    /** Pulls accessible spaces, key metadata, and operation deltas. */
    const syncNowUnlocked = async (
        options: SyncRunOptions = {},
    ): Promise<boolean> => {
        if (!navigator.onLine) {
            markSyncFailure(localized("You are offline.", "Нет подключения к сети."), true);
            return false;
        }
        if (options.showLoading) setLoading("sync-now");
        markSyncing();
        try {
            const response = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.listSpaces($appState.cloudBaseUrl, accessToken),
            ));
            const recoveryResponse = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.listRecoveryKeyPackages(
                    $appState.cloudBaseUrl,
                    accessToken,
                ),
            ));
            const recoveryPackages = new Map(
                recoveryResponse.packages.map((item) => [
                    `${item.space_id}:${item.key_epoch}`,
                    item.encrypted_key_package,
                ]),
            );
            const trashResponse = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.listTrashedSpaces(
                    $appState.cloudBaseUrl,
                    accessToken,
                ),
            ));
            const device = getActiveWebDevice();
            const collections: SpaceEntry[] = [];
            const nextSpaceMembers: Record<string, SpaceMemberSummary[]> = {};
            let syncedOperationCount = 0;
            const accessibleSpaceIds = new Set(
                response.spaces.map((space) => space.space_id),
            );
            pimItems = pimItems.filter((item) =>
                accessibleSpaceIds.has(item.spaceId),
            );
            operationStates = operationStates.filter((state) =>
                accessibleSpaceIds.has(state.spaceId),
            );
            syncCursors = Object.fromEntries(
                Object.entries(syncCursors).filter(([spaceId]) =>
                    accessibleSpaceIds.has(spaceId),
                ),
            );
            for (const space of response.spaces) {
                if (space.role === "owner") {
                    const memberDirectory = await inWorkspace(withAccessRetry((accessToken) =>
                        cloudApi.listSpaceMembers(
                            $appState.cloudBaseUrl,
                            space.space_id,
                            accessToken,
                        ),
                    ));
                    nextSpaceMembers[space.space_id] = memberDirectory.members;
                }
                let key = await inWorkspace(loadSpaceKey(space.space_id, space.key_epoch));
                if (!key) {
                    const recoveryPackage = recoveryPackages.get(
                        `${space.space_id}:${space.key_epoch}`,
                    );
                    if (recoveryPackage) {
                        key = await inWorkspace(withActiveMasterKey((masterKey) =>
                            unwrapSpaceKeyFromAccountRecovery(
                                masterKey,
                                decode(recoveryPackage),
                            ),
                        ));
                        if (key.length !== 32) {
                            throw new Error(
                                `Invalid recovery key package for space ${space.space_id}`,
                            );
                        }
                        await inWorkspace(storeSpaceKey(space.space_id, space.key_epoch, key));
                    }
                }
                if (!key) {
                    const packageForDevice = space.device_key_packages.find(
                        (item) =>
                            item.device_id === device.deviceId &&
                            item.key_epoch === space.key_epoch,
                    );
                    if (packageForDevice) {
                        key = await inWorkspace(unwrapSpaceKeyForDevice(
                            decode(packageForDevice.encrypted_key_package),
                            device.identity.hpke_private_key,
                        ));
                        await inWorkspace(storeSpaceKey(space.space_id, space.key_epoch, key));
                    }
                }
                const packageForThisDevice = space.device_key_packages.find(
                    (item) =>
                        item.device_id === device.deviceId &&
                        item.key_epoch === space.key_epoch,
                );
                if (key && !packageForThisDevice) {
                    const encryptedDevicePackage = encode(
                        await inWorkspace(wrapSpaceKeyForDevice(
                            key,
                            device.identity.hpke_public_key,
                        )),
                    );
                    await inWorkspace(withAccessRetry((accessToken) =>
                        cloudApi.putDeviceKeyPackage(
                            $appState.cloudBaseUrl,
                            space.space_id,
                            {
                                device_id: device.deviceId,
                                key_epoch: space.key_epoch,
                                encrypted_key_package: encryptedDevicePackage,
                            },
                            accessToken,
                        ),
                    ));
                }
                if (
                    key &&
                    !recoveryPackages.has(`${space.space_id}:${space.key_epoch}`)
                ) {
                    const recoveryPackage = await inWorkspace(withActiveMasterKey(
                        async (masterKey) =>
                            encode(await inWorkspace(wrapSpaceKeyForAccountRecovery(masterKey, key))),
                    ));
                    await inWorkspace(withAccessRetry((accessToken) =>
                        cloudApi.putRecoveryKeyPackage(
                            $appState.cloudBaseUrl,
                            space.space_id,
                            space.key_epoch,
                            recoveryPackage,
                            accessToken,
                        ),
                    ));
                }
                let name = `Space ${space.space_id.slice(0, 8)}`;
                if (key) {
                    try {
                        const metadata = decode(
                            await inWorkspace(decryptVaultBytes(key, space.encrypted_metadata)),
                        ) as { name?: string };
                        name = metadata.name?.trim() || name;
                    } catch {
                        requireWorkspaceCurrent();
                        // Preserve an opaque fallback name for corrupt/old metadata.
                    }
                }
                collections.push({
                    id: space.space_id,
                    name,
                    keyAvailable: Boolean(key),
                    keyEpoch: space.key_epoch,
                    role: space.role,
                    syncedItems: 0,
                });
                if (key) {
                    syncedOperationCount += await inWorkspace(syncSpaceOperations(
                        space.space_id,
                        Math.max(
                            space.history_start_seq,
                            space.current_state_start_seq,
                        ),
                        true,
                    ));
                }
            }

            const queued = await inWorkspace(listQueuedOperationEnvelopes());
            for (const envelope of queued) {
                const key = await inWorkspace(loadSpaceKey(envelope.space_id, envelope.key_epoch));
                if (!key) continue;
                const plaintext = await inWorkspace(openOperationEnvelope(envelope, key));
                if (envelope.envelope_kind === "operation") {
                    await inWorkspace(applyPimOperation(
                        envelope.space_id,
                        envelope.stream_id,
                        envelope.client_op_id,
                        decodePimOperation(plaintext),
                    ));
                } else if (envelope.envelope_kind === "snapshot") {
                    await inWorkspace(applyPimSnapshot(
                        envelope.space_id,
                        envelope.stream_id,
                        decodePimSnapshot(plaintext),
                    ));
                }
            }
            const flushed = await inWorkspace(flushOutbox());
            await inWorkspace(storeMaterializedPimState(
                pimItems,
                operationStates,
                syncCursors,
            ));

            const trash: SpaceEntry[] = [];
            for (const space of trashResponse.spaces) {
                const key = await inWorkspace(loadSpaceKey(space.space_id, space.key_epoch));
                let name = `Space ${space.space_id.slice(0, 8)}`;
                if (key) {
                    try {
                        const metadata = decode(
                            await inWorkspace(decryptVaultBytes(key, space.encrypted_metadata)),
                        ) as { name?: string };
                        name = metadata.name?.trim() || name;
                    } catch {
                        requireWorkspaceCurrent();
                        // Keep opaque fallback when local key or metadata is stale.
                    }
                }
                trash.push({
                    id: space.space_id,
                    name,
                    keyAvailable: Boolean(key),
                    keyEpoch: space.key_epoch,
                    role: space.role,
                    syncedItems: 0,
                });
            }
            trashedCollections = trash;
            spaceMembers = nextSpaceMembers;
            for (const collection of collections) {
                collection.syncedItems = operationStates.filter(
                    (operation) => operation.spaceId === collection.id,
                ).length;
            }

            appState.update((state) => ({
                ...state,
                collections,
                syncedItemsTotal: operationStates.length,
                lastSyncedSeq: Math.max(0, ...Object.values(syncCursors)),
            }));
            const pending = (await inWorkspace(listQueuedOperationEnvelopes())).length;
            markSyncSuccess(pending);
            lastMetadataSyncAt = Date.now();
            if (options.announce) {
                notify(
                    localized(
                        `Sync completed: ${syncedOperationCount} operations, ${flushed} outbox items uploaded.`,
                        `Синхронизация завершена: операций — ${syncedOperationCount}, отправлено из очереди — ${flushed}.`,
                    ),
                    { kind: "success", source: localized("Sync", "Синхронизация") },
                );
            }
            return true;
        } catch (error) {
            if (!isWorkspaceCurrent()) return false;
            const message =
                error instanceof Error ? error.message : String(error);
            markSyncFailure(message, !navigator.onLine);
            if (options.announce) {
                notify(`${localized("Sync failed", "Ошибка синхронизации")}: ${message}`, {
                    kind: "error",
                    source: localized("Sync", "Синхронизация"),
                    persistent: true,
                });
            }
            return false;
        } finally {
            if (options.showLoading) clearLoading();
        }
    };

    /** Fast path used by automatic sync after space keys are already known. */
    const syncOperationDeltasUnlocked = async (): Promise<boolean> => {
        if (!navigator.onLine) {
            markSyncFailure(localized("You are offline.", "Нет подключения к сети."), true);
            return false;
        }
        markSyncing();
        try {
            const flushed = await inWorkspace(flushOutbox());
            for (const collection of $appState.collections) {
                if (!collection.keyAvailable) continue;
                await inWorkspace(syncSpaceOperations(collection.id));
            }
            await inWorkspace(storeMaterializedPimState(
                pimItems,
                operationStates,
                syncCursors,
            ));
            const pending = (await inWorkspace(listQueuedOperationEnvelopes())).length;
            appState.update((state) => ({
                ...state,
                collections: state.collections.map((collection) => ({
                    ...collection,
                    syncedItems: operationStates.filter(
                        (operation) => operation.spaceId === collection.id,
                    ).length,
                })),
                syncedItemsTotal: operationStates.length,
                lastSyncedSeq: Math.max(0, ...Object.values(syncCursors)),
            }));
            markSyncSuccess(pending);
            if (flushed > 0) setPendingOperations(pending);
            return true;
        } catch (error) {
            if (!isWorkspaceCurrent()) return false;
            const message = error instanceof Error ? error.message : String(error);
            markSyncFailure(message, !navigator.onLine);
            return false;
        }
    };

    // --- Sync and view through the core engine ------------------------------------

    /** Calls the engine; a call the engine restarted under is made again with the same arguments. */
    const engineCall = <M extends EngineMethod>(
        method: M,
        args: EngineMethods[M]["args"],
    ): Promise<EngineMethods[M]["result"]> => {
        const client = engine;
        if (!client) {
            return Promise.reject(new Error(localized("Sign in first.", "Сначала войдите.")));
        }
        return inWorkspace(callAgain(() => client.call(method, args)));
    };

    /** Runs syncs one after another, so that two never fetch the catalog at once. */
    const serialized = <T>(run: () => Promise<T>): Promise<T> => {
        const next = syncTail.then(run, run);
        syncTail = next.catch(() => {});
        return next;
    };

    /** The spaces whose keys the engine has, as of its last statuses. */
    let availableSpaces = "";

    const showStatuses = (statuses: SpaceStatus[]) => {
        if (!isWorkspaceCurrent()) return;
        setPendingOperations(statuses.reduce((sum, status) => sum + status.pending, 0));
        // The engine lists the items of the spaces it knows: when the owner tab has
        // registered or forgotten a key, every tab reads its items again.
        const available = statuses
            .filter((status) => status.available)
            .map((status) => status.spaceId)
            .sort()
            .join(",");
        if (available !== availableSpaces) {
            availableSpaces = available;
            void loadView().catch(() => {});
        }
    };

    /**
     * Reads the items and the trash of `spaceIds` (every space without them) and the
     * counters from the engine. Reads run one after another, so an older answer never
     * replaces a newer one.
     */
    const loadView = (spaceIds?: string[]): Promise<void> => {
        const run = async () => {
            if (!engine) return;
            if (spaceIds) {
                for (const spaceId of spaceIds) {
                    const [items, deleted] = await Promise.all([
                        engineCall("listItems", [spaceId]),
                        engineCall("listDeletedItems", [spaceId]),
                    ]);
                    pimItems = replaceSpaces(pimItems, [spaceId], items.map(viewItem));
                    deletedItems = replaceSpaces(deletedItems, [spaceId], deleted.map(trashEntry));
                }
            } else {
                const [items, deleted] = await Promise.all([
                    engineCall("listItems", []),
                    engineCall("listDeletedItems", []),
                ]);
                pimItems = items.map(viewItem);
                deletedItems = deleted.map(trashEntry);
            }
            const counts = await engineCall("itemCounts", []);
            const bySpace = new Map(counts.map((count) => [count.spaceId, count.items]));
            appState.update((state) => ({
                ...state,
                collections: state.collections.map((collection) => ({
                    ...collection,
                    syncedItems: bySpace.get(collection.id) ?? 0,
                })),
                syncedItemsTotal: counts.reduce((sum, count) => sum + count.items, 0),
            }));
        };
        const next = viewTail.then(run, run);
        viewTail = next.catch(() => {});
        return next;
    };

    /**
     * Fetches the catalog: the spaces, their roles, key packages and names, the
     * trashed spaces and the members of owned spaces. Keys come from this device's
     * package or the account's recovery package, as before.
     */
    const refreshCatalog = async (): Promise<EngineCatalog | null> => {
        const version = spacesVersion;
        const response = await inWorkspace(withAccessRetry((accessToken) =>
            cloudApi.listSpaces($appState.cloudBaseUrl, accessToken),
        ));
        const recoveryResponse = await inWorkspace(withAccessRetry((accessToken) =>
            cloudApi.listRecoveryKeyPackages(
                $appState.cloudBaseUrl,
                accessToken,
            ),
        ));
        const recoveryPackages = new Map(
            recoveryResponse.packages.map((item) => [
                `${item.space_id}:${item.key_epoch}`,
                item.encrypted_key_package,
            ]),
        );
        const trashResponse = await inWorkspace(withAccessRetry((accessToken) =>
            cloudApi.listTrashedSpaces(
                $appState.cloudBaseUrl,
                accessToken,
            ),
        ));
        const device = getActiveWebDevice();
        const collections: SpaceEntry[] = [];
        const remembered: RememberedSpace[] = [];
        const nextSpaceMembers: Record<string, SpaceMemberSummary[]> = {};
        for (const space of response.spaces) {
            if (space.role === "owner") {
                const memberDirectory = await inWorkspace(withAccessRetry((accessToken) =>
                    cloudApi.listSpaceMembers(
                        $appState.cloudBaseUrl,
                        space.space_id,
                        accessToken,
                    ),
                ));
                nextSpaceMembers[space.space_id] = memberDirectory.members;
            }
            let key = await inWorkspace(loadSpaceKey(space.space_id, space.key_epoch));
            if (!key) {
                const recoveryPackage = recoveryPackages.get(
                    `${space.space_id}:${space.key_epoch}`,
                );
                if (recoveryPackage) {
                    key = await inWorkspace(withActiveMasterKey((masterKey) =>
                        unwrapSpaceKeyFromAccountRecovery(
                            masterKey,
                            decode(recoveryPackage),
                        ),
                    ));
                    if (key.length !== 32) {
                        throw new Error(
                            `Invalid recovery key package for space ${space.space_id}`,
                        );
                    }
                    await inWorkspace(storeSpaceKey(space.space_id, space.key_epoch, key));
                }
            }
            const packageForThisDevice = space.device_key_packages.find(
                (item) =>
                    item.device_id === device.deviceId &&
                    item.key_epoch === space.key_epoch,
            );
            if (!key && packageForThisDevice) {
                key = await inWorkspace(unwrapSpaceKeyForDevice(
                    decode(packageForThisDevice.encrypted_key_package),
                    device.identity.hpke_private_key,
                ));
                await inWorkspace(storeSpaceKey(space.space_id, space.key_epoch, key));
            }
            if (key && !packageForThisDevice) {
                const encryptedDevicePackage = encode(
                    await inWorkspace(wrapSpaceKeyForDevice(
                        key,
                        device.identity.hpke_public_key,
                    )),
                );
                await inWorkspace(withAccessRetry((accessToken) =>
                    cloudApi.putDeviceKeyPackage(
                        $appState.cloudBaseUrl,
                        space.space_id,
                        {
                            device_id: device.deviceId,
                            key_epoch: space.key_epoch,
                            encrypted_key_package: encryptedDevicePackage,
                        },
                        accessToken,
                    ),
                ));
            }
            if (
                key &&
                !recoveryPackages.has(`${space.space_id}:${space.key_epoch}`)
            ) {
                const spaceKey = key;
                const recoveryPackage = await inWorkspace(withActiveMasterKey(
                    async (masterKey) =>
                        encode(await inWorkspace(wrapSpaceKeyForAccountRecovery(masterKey, spaceKey))),
                ));
                await inWorkspace(withAccessRetry((accessToken) =>
                    cloudApi.putRecoveryKeyPackage(
                        $appState.cloudBaseUrl,
                        space.space_id,
                        space.key_epoch,
                        recoveryPackage,
                        accessToken,
                    ),
                ));
            }
            const name = await spaceName(space.space_id, key, space.encrypted_metadata);
            collections.push({
                id: space.space_id,
                name,
                keyAvailable: Boolean(key),
                keyEpoch: space.key_epoch,
                role: space.role,
                syncedItems: 0,
            });
            if (key) {
                remembered.push({
                    spaceId: space.space_id,
                    name,
                    keyEpoch: space.key_epoch,
                    key,
                    // Where this account's view of the log starts: its membership,
                    // or the last complete snapshot of the current key.
                    syncStartSeq: String(Math.max(space.history_start_seq, space.current_state_start_seq)),
                    readOnly: space.role === "reader",
                });
            }
        }

        const trash: SpaceEntry[] = [];
        for (const space of trashResponse.spaces) {
            const key = await inWorkspace(loadSpaceKey(space.space_id, space.key_epoch));
            trash.push({
                id: space.space_id,
                name: await spaceName(space.space_id, key, space.encrypted_metadata),
                keyAvailable: Boolean(key),
                keyEpoch: space.key_epoch,
                role: space.role,
                syncedItems: 0,
            });
        }
        // This tab changed its spaces meanwhile: the list may lack the change.
        if (version !== spacesVersion) return null;
        catalogVersion = version;
        trashedCollections = trash;
        spaceMembers = nextSpaceMembers;
        const previous = new Map($appState.collections.map((collection) => [collection.id, collection.syncedItems]));
        for (const collection of collections) {
            collection.syncedItems = previous.get(collection.id) ?? 0;
        }
        appState.update((state) => ({ ...state, collections }));
        const catalog: EngineCatalog = {
            spaces: remembered,
            listedIds: response.spaces.map((space) => space.space_id),
        };
        engineCatalog = catalog;
        catalogFetchedAt = Date.now();
        lastMetadataSyncAt = catalogFetchedAt;
        return catalog;
    };

    const spaceName = async (
        spaceId: string,
        key: Uint8Array | null,
        encryptedMetadata: Uint8Array,
    ): Promise<string> => {
        const fallback = `Space ${spaceId.slice(0, 8)}`;
        if (!key) return fallback;
        try {
            const metadata = decode(
                await inWorkspace(decryptVaultBytes(key, encryptedMetadata)),
            ) as { name?: string };
            return metadata.name?.trim() || fallback;
        } catch {
            requireWorkspaceCurrent();
            // Preserve an opaque fallback name for corrupt/old metadata.
            return fallback;
        }
    };

    /** The spaces a sync pass stopped in, with the reason, as the sync status says it. */
    const stoppedText = (reports: Record<string, SpaceSyncReport>): string => {
        const names = new Map($appState.collections.map((collection) => [collection.id, collection.name]));
        return Object.entries(reports)
            .filter(([, report]) => report.stopped)
            .map(([spaceId, report]) => `${names.get(spaceId) ?? spaceId.slice(0, 8)}: ${report.stopped?.reason}`)
            .join("; ");
    };

    const appliedCount = (reports: Record<string, SpaceSyncReport>): number =>
        Object.values(reports).reduce((sum, report) => sum + Number(report.applied), 0);

    /** After a pass: the statuses, and whether a space stopped. */
    const finishPass = async (reports: Record<string, SpaceSyncReport>): Promise<boolean> => {
        // A space trashed, left or rotated away: the next pass fetches the catalog first.
        if (catalogIsStale(reports)) markCatalogStale();
        const statuses = await engineCall("spaceStatuses", []);
        showStatuses(statuses);
        const pending = statuses.reduce((sum, status) => sum + status.pending, 0);
        const stopped = stoppedText(reports);
        if (stopped) {
            markSyncFailure(
                `${localized("Some spaces did not sync", "Некоторые пространства не синхронизировались")}: ${stopped}`,
                !navigator.onLine,
            );
            setPendingOperations(pending);
            return false;
        }
        markSyncSuccess(pending);
        return true;
    };

    interface FullSyncOptions {
        announce?: boolean;
        showLoading?: boolean;
        /** Also sync in a tab that does not own the engine (the owner runs it). */
        evenAsFollower?: boolean;
    }

    /**
     * Fetches the catalog; the owner tab then gives the engine its keys in order
     * (new keys, vanished spaces, remembered spaces, held edits) and syncs every
     * space. One space that stops does not stop the others.
     */
    const fullSyncNow = async (options: FullSyncOptions = {}): Promise<boolean> => {
        if (!navigator.onLine) {
            markSyncFailure(localized("You are offline.", "Нет подключения к сети."), true);
            withoutCatalog();
            return false;
        }
        catalogTriedAt = Date.now();
        if (options.showLoading) setLoading("sync-now");
        markSyncing();
        try {
            const catalog = await refreshCatalog();
            const client = engine;
            let reports: Record<string, SpaceSyncReport> = {};
            // A catalog fetched while this tab changed its spaces is not given to the
            // engine: it may lack a space just registered. The pass that change queued
            // fetches a newer one.
            const applied = client && catalog
                ? await inWorkspace(applyCatalog(client, engineKeys, catalog, catalogIsCurrent))
                : false;
            if (client && applied) {
                reports = await engineCall("syncSpaces", []);
            } else if (client && options.evenAsFollower) {
                reports = await engineCall("syncSpaces", []);
            }
            const synced = await finishPass(reports);
            if (options.announce) {
                const stopped = stoppedText(reports);
                notify(
                    localized(
                        `Sync completed: ${appliedCount(reports)} operations received.${stopped ? ` Not synced: ${stopped}.` : ""}`,
                        `Синхронизация завершена: получено операций — ${appliedCount(reports)}.${stopped ? ` Не синхронизированы: ${stopped}.` : ""}`,
                    ),
                    { kind: synced ? "success" : "warning", source: localized("Sync", "Синхронизация") },
                );
            }
            return synced;
        } catch (error) {
            if (!isWorkspaceCurrent()) return false;
            const message = engineErrorText(error, $locale);
            markSyncFailure(message, !navigator.onLine);
            withoutCatalog();
            if (options.announce) {
                notify(`${localized("Sync failed", "Ошибка синхронизации")}: ${message}`, {
                    kind: "error",
                    source: localized("Sync", "Синхронизация"),
                    persistent: true,
                });
            }
            return false;
        } finally {
            if (options.showLoading) clearLoading();
        }
    };

    const fullSync = (options: FullSyncOptions = {}): Promise<boolean> =>
        serialized(() => fullSyncNow(options));

    const syncNow = (): Promise<boolean> =>
        fullSync({ announce: true, showLoading: true, evenAsFollower: true });

    /**
     * The owner tab's automatic cycle: the catalog when it is old, else the keys it
     * has not registered yet, then every space.
     */
    const automaticCycle = (): Promise<boolean> => serialized(async () => {
        if (!engineCatalog || !catalogIsCurrent() || Date.now() - catalogFetchedAt >= CATALOG_MAX_AGE_MS) {
            return fullSyncNow();
        }
        const client = engine;
        if (!client || !navigator.onLine) return false;
        try {
            // A space this tab creates or joins meanwhile stops it before it forgets
            // that space's new key or holds its edits; the next cycle fetches again.
            if (!(await inWorkspace(applyCatalog(client, engineKeys, engineCatalog, catalogIsCurrent)))) return false;
            markSyncing();
            return await finishPass(await engineCall("syncSpaces", []));
        } catch (error) {
            if (isWorkspaceCurrent()) markSyncFailure(engineErrorText(error, $locale), !navigator.onLine);
            return false;
        }
    });

    /** The next pass fetches the catalog before it gives the engine any key or hold. */
    const markCatalogStale = () => {
        catalogFetchedAt = 0;
    };

    /** Until a catalog comes, the spaces the engine's cache remembers are the list. */
    const showCachedSpaces = (spaces: CachedSpace[]) => {
        if (engineCatalog) return;
        appState.update((state) => ({
            ...state,
            collections: spaces.map((space) => ({
                id: space.spaceId,
                name: space.name,
                keyAvailable: true,
                keyEpoch: space.keyEpoch,
                // The cache keeps no role: owner actions wait for the catalog.
                role: space.readOnly ? "reader" : "editor",
                syncedItems: 0,
            })),
        }));
        void loadView().catch(() => {});
    };

    /** When this tab last started to fetch the catalog. */
    let catalogTriedAt = 0;
    let catalogRetry: ReturnType<typeof setTimeout> | null = null;

    /**
     * The catalog could not be fetched and this tab has none: it shows the spaces the
     * engine's cache remembers (read through the owner, with no key), and a follower
     * tries the catalog again; the owner's automatic cycle does that in the owner.
     */
    const withoutCatalog = () => {
        const client = engine;
        if (engineCatalog || !client || !isWorkspaceCurrent()) return;
        void engineCall("rememberedSpaces", [])
            .then((spaces) => {
                if (isWorkspaceCurrent()) showCachedSpaces(spaces);
            })
            .catch(() => {});
        if (client.isLeader || catalogRetry) return;
        catalogRetry = setTimeout(() => {
            catalogRetry = null;
            if (!engineCatalog && isWorkspaceCurrent() && !engine?.isLeader) void fullSync();
        }, AUTO_SYNC_INTERVAL_MS);
    };

    /**
     * A follower with no catalog tries it again when the network or the owner's sync
     * says something changed, no more often than the owner's cycle.
     */
    const retryCatalogSoon = () => {
        if (engineCatalog || !engine || engine.isLeader || !isWorkspaceCurrent()) return;
        if (Date.now() - catalogTriedAt < AUTO_SYNC_INTERVAL_MS) return;
        void fullSync();
    };

    /** Counts this tab's changes of spaces: a catalog fetched across one is outdated. */
    let spacesVersion = 0;
    /** The `spacesVersion` the held catalog was fetched at. */
    let catalogVersion = 0;
    /** Whether the held catalog was fetched after this tab's last change of spaces. */
    const catalogIsCurrent = () => catalogVersion === spacesVersion;

    /**
     * This tab created, joined, trashed or restored a space: it fetches its catalog
     * again and tells the account's other tabs to do so. No key goes to another tab.
     */
    const spacesChangedHere = () => {
        spacesVersion += 1;
        markCatalogStale();
        engine?.catalogChanged();
        void fullSync();
    };

    /**
     * A space this tab has just created or joined: in the owner tab, the engine gets
     * its key at once, so that a save into it waits for no catalog or sync. A
     * follower gives no key: the owner registers it from the catalog it fetches
     * again, and a save before that is refused (`missing_key`) and can be repeated.
     */
    const registerNewSpace = async (space: RememberedSpace) => {
        const client = engine;
        if (!client?.isLeader) return;
        if (engineKeys.epochOf(space.spaceId) === space.keyEpoch) return;
        try {
            await callAgain(() => {
                // Asked again before every try: a tab that lost the engine meanwhile
                // would take it back with a key.
                if (!client.isLeader) throw new Error("This tab no longer owns the engine.");
                return client.call("registerSpaceKey", [space.spaceId, space.keyEpoch, space.key, space.syncStartSeq]);
            });
            engineKeys.registered(space.spaceId, space.keyEpoch);
        } catch (error) {
            // The space exists on the server: the catalog fetched next registers it.
            console.warn("Kamori could not give the engine the new space's key", error);
        }
    };

    /** The session ended (Kamori's 401 on a refresh): the page signs in again. */
    const endSession = () => {
        tokenStore.clear();
        appState.update((state) => ({
            ...state,
            accessToken: null,
            totpContinuationToken: null,
        }));
    };

    /** Another tab signed out, or into another account: this one is signed out too. */
    const showSignedOut = (notice: string) => {
        tokenStore.clear();
        lockWebVault();
        resetSyncState();
        appState.update((state) => ({
            ...state,
            currentUsername: "",
            accessToken: null,
            totpContinuationToken: null,
            collections: [],
        }));
        notify(notice, { kind: "warning", source: "Kamori" });
    };

    const onEngineStopped = (client: EngineClient, reason: StopReason) => {
        // A sign-out from this page's layout has already let go of the client.
        if (!isWorkspaceCurrent() || currentEngine() !== client) return;
        if (reason === "protocol_mismatch") {
            notify(RELOAD_TEXT[$locale], { kind: "error", source: "Kamori", persistent: true });
            return;
        }
        setCurrentEngine(null);
        showSignedOut(reason === "signed_out"
            ? localized("You signed out in another tab.", "Вы вышли из аккаунта в другой вкладке.")
            : localized("Another account signed in in another tab.", "В другой вкладке выполнен вход в другой аккаунт."));
    };

    /**
     * Starts this tab's engine client. Only for the account the page has confirmed:
     * the session's account (from the sign-in or the refresh) is the vault's.
     */
    const startEngine = async () => {
        const isCurrent = isWorkspaceCurrent;
        const cloudBaseUrl = $appState.cloudBaseUrl;
        const username = $appState.currentUsername;
        const scope = await accountScope(cloudBaseUrl, username);
        if (!isCurrent()) return;
        if (!username || scope !== activeWebVaultScope()) {
            setNotice(localized(
                "This browser's encrypted data belongs to another account. Sign in again.",
                "Зашифрованные данные этого браузера принадлежат другому аккаунту. Войдите снова.",
            ), { kind: "error" });
            return;
        }
        const client = engineClient({
            scope,
            lifetime: nextEngineLifetime(),
            bootstrap: (local) => {
                const device = getActiveWebDevice();
                return withActiveMasterKey((masterKey) => bootstrapEngine(local, {
                    open: {
                        scope,
                        masterKey,
                        cloudBaseUrl,
                        deviceIdentity: {
                            deviceId: device.deviceId,
                            signingPrivateKey: device.identity.signing_private_key,
                        },
                        account: username,
                        accessToken: tokenStore.getAccessToken() ?? undefined,
                    },
                    // No catalog here: one this tab kept as a follower can be old, and a
                    // bootstrap never holds spaces as missing on it. The engine starts
                    // from the spaces its cache remembers; the pass that follows the
                    // `leader` event fetches the catalog and holds what it no longer lists.
                    catalog: null,
                    keys: engineKeys,
                    onRemembered: (spaces) => {
                        if (isCurrent()) showCachedSpaces(spaces);
                    },
                    onSetAside: () => setNotice(localized(
                        "The local copy of your data could not be read. It was set aside and is being rebuilt from the server.",
                        "Локальную копию данных не удалось прочитать. Она отложена, данные заново загружаются с сервера.",
                    ), { kind: "warning" }),
                }));
            },
            accessTokens: accessTokenAnswers({
                getAccessToken: () => tokenStore.getAccessToken(),
                refresh: () => cloudApi.refresh(cloudBaseUrl),
                onAccessTokenRotated: (accessToken) => {
                    if (isCurrent()) persistRotatedAccessToken(accessToken);
                },
                onSessionEnded: () => {
                    if (isCurrent()) endSession();
                },
            }, { scope, scopeOf: (name) => accountScope(cloudBaseUrl, name) }),
        });
        engine = client;
        setCurrentEngine(client);
        client.on("changed", ({ spaceIds }) => {
            if (!isCurrent()) return;
            void loadView(spaceIds).catch(() => {});
            retryCatalogSoon();
        });
        client.on("status", ({ statuses }) => {
            showStatuses(statuses);
            if (isCurrent()) retryCatalogSoon();
        });
        client.on("unresponsive", ({ waiting }) => {
            engineUnresponsive = waiting;
        });
        client.on("stopped", ({ reason }) => onEngineStopped(client, reason));
        // Another tab changed the account's spaces: fetch the catalog again here too.
        client.on("catalogChanged", () => {
            if (!isCurrent()) return;
            markCatalogStale();
            void fullSync();
        });
        // A new owner never acts on the catalog it had as a follower: its first pass
        // fetches it before any hold of missing spaces.
        client.on("leader", ({ isLocal }) => {
            if (!isCurrent() || !isLocal) return;
            markCatalogStale();
            void fullSync();
        });
        client.startAutoSync(AUTO_SYNC_INTERVAL_MS, () => automaticCycle());
        void loadView().catch((error) => {
            if (isCurrent()) setNotice(engineErrorText(error, $locale), { kind: "error" });
        });
        // Every tab fetches its own catalog for names and roles; the owner also syncs.
        void fullSync();
    };

    /** A page back from the back-forward cache may have missed a sign-out: ask the server. */
    const onPageShow = (event: PageTransitionEvent) => {
        const client = engine;
        if (!event.persisted || !client) return;
        const cloudBaseUrl = $appState.cloudBaseUrl;
        void (async () => {
            try {
                const rotated = await cloudApi.refresh(cloudBaseUrl);
                const username = rotated.username?.trim() ?? "";
                const scope = await accountScope(cloudBaseUrl, $appState.currentUsername);
                if (!username || (await accountScope(cloudBaseUrl, username)) !== scope) {
                    setCurrentEngine(null);
                    await client.close();
                    if (isWorkspaceCurrent()) showSignedOut(localized(
                        "Another account signed in in another tab.",
                        "В другой вкладке выполнен вход в другой аккаунт.",
                    ));
                    return;
                }
                if (isWorkspaceCurrent()) persistRotatedAccessToken(rotated.access_token);
            } catch (error) {
                if (refreshFailure(error) !== "session_ended") return;
                setCurrentEngine(null);
                await client.close();
                if (isWorkspaceCurrent()) showSignedOut(localized(
                    "Your session ended. Sign in again.",
                    "Сеанс завершён. Войдите снова.",
                ));
            }
        })();
    };

    /** Back online: the owner sends what waited. */
    const onOnline = () => {
        if (engine?.isLeader) void engineCall("sendPending", []).catch(() => {});
        else retryCatalogSoon();
    };

    const accountRecoveryPublicKey = (
        member: SpaceMemberSummary,
    ): Uint8Array => {
        const bundle = decode(member.public_key_bundle) as {
            version?: number;
            account_recovery_public_key?: unknown;
        };
        if (bundle.version !== 2) {
            throw new Error(
                `Member ${member.username} has an invalid recovery public key.`,
            );
        }
        try {
            return normalizeByteArray(
                bundle.account_recovery_public_key,
                32,
                `Member ${member.username} recovery public key`,
            );
        } catch {
            throw new Error(
                `Member ${member.username} has an invalid recovery public key.`,
            );
        }
    };

    const buildRotationSnapshots = async (
        spaceId: string,
        newKeyEpoch: number,
        newSpaceKey: Uint8Array,
        baseSpaceSeq: number,
    ) => {
        const latestBranches = new Map<string, MaterializedOperationState>();
        for (const state of operationStates.filter(
            (candidate) => candidate.spaceId === spaceId,
        )) {
            if (state.spaceSeq === 0) {
                throw new Error(
                    "Every local operation must be uploaded before access can be revoked.",
                );
            }
            const branchKey = `${state.logicalResourceId}:${state.projectionId}`;
            const previous = latestBranches.get(branchKey);
            if (
                !previous ||
                state.spaceSeq > previous.spaceSeq ||
                (state.spaceSeq === previous.spaceSeq &&
                    state.clientOpId > previous.clientOpId)
            ) {
                latestBranches.set(branchKey, state);
            }
        }
        const streams = new Map<string, MaterializedOperationState[]>();
        for (const state of latestBranches.values()) {
            const branches = streams.get(state.logicalResourceId) ?? [];
            branches.push(state);
            streams.set(state.logicalResourceId, branches);
        }
        const device = getActiveWebDevice();
        return Promise.all(
            [...streams.entries()]
                .sort(([left], [right]) => left.localeCompare(right))
                .map(async ([streamId, states]) => {
                    states.sort((left, right) =>
                        left.projectionId.localeCompare(right.projectionId),
                    );
                    const resourceKind = states[0].kind;
                    if (states.some((state) => state.kind !== resourceKind)) {
                        throw new Error("A PIM stream contains mixed resource kinds.");
                    }
                    const branches: PimSnapshotBranchV2[] = states.map((state) => ({
                        projection_resource_id: state.projectionId,
                        head_operation_id: state.clientOpId,
                        deleted: state.deleted,
                        materialized_projection: state.deleted
                            ? new Uint8Array()
                            : textEncoder.encode(state.materializedProjection),
                    }));
                    const snapshot: PimSnapshotV2 = {
                        schema_version: 2,
                        covers_through_space_seq: baseSpaceSeq,
                        resource_kind: resourceKind,
                        resource_id: streamId,
                        branches,
                    };
                    return sealOperationEnvelope({
                        spaceId,
                        streamId,
                        clientOpId: crypto.randomUUID(),
                        authorDeviceId: device.deviceId,
                        keyEpoch: newKeyEpoch,
                        envelopeKind: "snapshot",
                        plaintext: encodePimSnapshot(snapshot),
                        spaceKey: newSpaceKey,
                        signingPrivateKey: device.identity.signing_private_key,
                    });
                }),
        );
    };

    const rotateSpaceKeyForMembershipChange = async (
        collection: SpaceEntry,
        target?: SpaceMemberSummary,
    ): Promise<{ keyEpoch: number; rotationId: string; spaceKey: Uint8Array }> => {
        const fetchedBefore = catalogFetchedAt;
        await inWorkspace(fullSync());
        if (catalogFetchedAt === fetchedBefore) {
            throw new Error("A complete sync is required before key rotation.");
        }
        const refreshedCollection = $appState.collections.find(
            (item) => item.id === collection.id,
        );
        if (!refreshedCollection || refreshedCollection.role !== "owner") {
            throw new Error("Only the current space owner can rotate membership keys.");
        }
        const synced = await engineCall("syncSpace", [collection.id]);
        if (synced.stopped) {
            throw new Error("A complete sync is required before key rotation.");
        }
        // Only this device's own unsent edits stop a rotation (Task 8 adds the
        // rules for held edits and the RU/EN text).
        const status = (await engineCall("spaceStatuses", [])).find(
            (entry) => entry.spaceId === collection.id,
        );
        if (status && status.pending > 0) {
            throw new Error("The encrypted outbox must be empty before key rotation.");
        }
        const [membersResponse, devicesResponse] = await inWorkspace(Promise.all([
            withAccessRetry((accessToken) =>
                cloudApi.listSpaceMembers(
                    $appState.cloudBaseUrl,
                    collection.id,
                    accessToken,
                ),
            ),
            withAccessRetry((accessToken) =>
                cloudApi.listSpaceDevices(
                    $appState.cloudBaseUrl,
                    collection.id,
                    accessToken,
                ),
            ),
        ]));
        if (
            target &&
            !membersResponse.members.some(
                (member) =>
                    member.user_id === target.user_id && member.role !== "owner",
            )
        ) {
            throw new Error("The member is no longer active in this space.");
        }
        const newKeyEpoch = refreshedCollection.keyEpoch + 1;
        const newSpaceKey = crypto.getRandomValues(new Uint8Array(32));
        const remainingMembers = membersResponse.members.filter(
            (member) => !target || member.user_id !== target.user_id,
        );
        const remainingDevices = devicesResponse.devices.filter(
            (device) =>
                device.active && (!target || device.user_id !== target.user_id),
        );
        const remainingDevicePackages = await inWorkspace(Promise.all(
            remainingDevices.map(async (device) => ({
                device_id: device.device_id,
                key_epoch: newKeyEpoch,
                encrypted_key_package: encode(
                    await inWorkspace(wrapSpaceKeyForDevice(
                        newSpaceKey,
                        device.hpke_public_key,
                    )),
                ),
            })),
        ));
        const remainingRecoveryPackages = await inWorkspace(Promise.all(
            remainingMembers.map(async (member) => ({
                user_id: member.user_id,
                key_epoch: newKeyEpoch,
                encrypted_key_package: encode(
                    await inWorkspace(wrapSpaceKeyForDevice(
                        newSpaceKey,
                        accountRecoveryPublicKey(member),
                    )),
                ),
            })),
        ));
        // One read of the engine's cache: how far the log was received, a signed
        // snapshot of each item known in full through it, and the items known in part.
        // It carries the new key, so it runs in the tab that owns the engine.
        const inputs = await engineCall("rotationInputs", [collection.id, newKeyEpoch, newSpaceKey]);
        const baseSpaceSeq = Number(inputs.base);
        const snapshots = inputs.snapshots;
        const quarantinedStreams = inputs.quarantinedStreams;
        const rotationId = crypto.randomUUID();
        const payload = {
            rotation_id: rotationId,
            expected_key_epoch: refreshedCollection.keyEpoch,
            new_key_epoch: newKeyEpoch,
            base_space_seq: baseSpaceSeq,
            new_encrypted_metadata: await inWorkspace(encryptVaultBytes(
                newSpaceKey,
                encode({ name: refreshedCollection.name }),
            )),
            remaining_device_packages: remainingDevicePackages,
            remaining_recovery_packages: remainingRecoveryPackages,
            snapshots,
            quarantined_streams: quarantinedStreams,
        };
        if (target) {
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.revokeSpaceMember(
                    $appState.cloudBaseUrl,
                    collection.id,
                    target.user_id,
                    payload,
                    accessToken,
                ),
            ));
        } else {
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.rotateSpaceKey(
                    $appState.cloudBaseUrl,
                    collection.id,
                    payload,
                    accessToken,
                ),
            ));
        }
        await inWorkspace(storeSpaceKey(collection.id, newKeyEpoch, newSpaceKey));
        // The new key reads the log from the rotation's base on, as on the phone.
        await engineCall("registerSpaceKey", [collection.id, newKeyEpoch, newSpaceKey, inputs.base]);
        engineKeys.registered(collection.id, newKeyEpoch);
        const fetchedAfterRotation = catalogFetchedAt;
        await inWorkspace(fullSync());
        if (catalogFetchedAt === fetchedAfterRotation) {
            throw new Error(
                "The key rotated successfully, but refreshing local state failed. Sync again to recover it.",
            );
        }
        return { keyEpoch: newKeyEpoch, rotationId, spaceKey: newSpaceKey };
    };

    const revokeSpaceMember = async (
        collection: SpaceEntry,
        target: SpaceMemberSummary,
    ) => {
        if (
            !window.confirm(
                localized(
                    `Remove ${target.username} from ${collection.name}? Their future access will be revoked and the space key will rotate.`,
                    `Удалить ${target.username} из «${collection.name}»? Доступ к будущим изменениям будет отозван, а ключ пространства — сменён.`,
                ),
            )
        ) {
            return;
        }
        setLoading(`member-revoke-${collection.id}-${target.user_id}`);
        try {
            await inWorkspace(rotateSpaceKeyForMembershipChange(collection, target));
            setNotice(
                localized(
                    `${target.username} was removed and the space key was rotated.`,
                    `${target.username} удалён, ключ пространства сменён.`,
                ),
            );
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Member removal failed", "Не удалось удалить участника")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    /**
     * Creates invite code client-side and uploads hash + encrypted payloads.
     */
    const issueInviteCode = async () => {
        const collectionId =
            selectedCollectionId || $appState.collections[0]?.id;
        if (!collectionId) {
            setNotice(localized(
                "Create at least one space first.",
                "Сначала создайте хотя бы одно пространство.",
            ));
            return;
        }

        const collection = $appState.collections.find(
            (item) => item.id === collectionId,
        );
        if (!collection) {
            setNotice(localized("Selected space not found.", "Выбранное пространство не найдено."));
            return;
        }
        if (collection.role !== "owner") {
            setNotice(localized(
                "Only the space owner can create membership invites.",
                "Только владелец пространства может создавать приглашения.",
            ));
            return;
        }

        setLoading("invite-generate");
        try {
            inviteRedeemedNote = "";
            const inviteCode = generateInviteCode();
            const rotated = await inWorkspace(rotateSpaceKeyForMembershipChange(collection));
            setLoading("invite-generate");
            const encryptedGroupKey = await inWorkspace(wrapCollectionKeyWithInviteCode(
                rotated.spaceKey,
                inviteCode,
            ));
            const encryptedNote = inviteNotePlaintext.trim()
                ? await inWorkspace(wrapBytesWithInviteCode(
                      textEncoder.encode(inviteNotePlaintext.trim()),
                      inviteCode,
                  ))
                : undefined;
            const inviteCodeHash = await inWorkspace(hashInviteCode(inviteCode));

            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.createInviteCode(
                    $appState.cloudBaseUrl,
                    {
                        space_id: collection.id,
                        rotation_id: rotated.rotationId,
                        role: inviteRole,
                        invite_code_hash: inviteCodeHash,
                        encrypted_key_package: encryptedGroupKey,
                        encrypted_note: encryptedNote,
                        ttl_minutes: Number(inviteTtlMinutes),
                    },
                    accessToken,
                ),
            ));

            inviteCodeIssued = inviteCode;
            inviteNotePlaintext = "";
            setNotice(localized("Invite code generated.", "Код приглашения создан."));
        } catch (error) {
            const message =
                error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Invite generation failed", "Не удалось создать приглашение")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    /**
     * Resolves invite code against cloud and decrypts wrapped collection key locally.
     */
    const redeemInviteCode = async () => {
        const code = inviteCodeToRedeem.trim();
        if (!code) {
            setNotice(localized("Invite code is required.", "Введите код приглашения."));
            return;
        }

        setLoading("invite-redeem");
        try {
            inviteRedeemedNote = "";
            const inviteCodeHash = await inWorkspace(hashInviteCode(code));
            const redeemed = await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.redeemInviteCode(
                    $appState.cloudBaseUrl,
                    inviteCodeHash,
                    accessToken,
                ),
            ));
            const collectionKey = await inWorkspace(unwrapCollectionKeyWithInviteCode(
                redeemed.encrypted_key_package,
                code,
            ));
            await inWorkspace(storeSpaceKey(redeemed.space_id, redeemed.key_epoch, collectionKey));
            spacesVersion += 1;
            markCatalogStale();
            await inWorkspace(registerNewSpace({
                spaceId: redeemed.space_id,
                name: `Shared ${redeemed.space_id.slice(0, 8)}`,
                keyEpoch: redeemed.key_epoch,
                key: collectionKey,
                syncStartSeq: String(Math.max(redeemed.history_start_seq, redeemed.current_state_start_seq)),
                readOnly: redeemed.role === "reader",
            }));
            const device = getActiveWebDevice();
            const devicePackage = encode(
                await inWorkspace(wrapSpaceKeyForDevice(
                    collectionKey,
                    device.identity.hpke_public_key,
                )),
            );
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.putDeviceKeyPackage(
                    $appState.cloudBaseUrl,
                    redeemed.space_id,
                    {
                        device_id: device.deviceId,
                        key_epoch: redeemed.key_epoch,
                        encrypted_key_package: devicePackage,
                    },
                    accessToken,
                ),
            ));
            const recoveryPackage = await inWorkspace(withActiveMasterKey(
                async (masterKey) =>
                    encode(
                        await inWorkspace(wrapSpaceKeyForAccountRecovery(
                            masterKey,
                            collectionKey,
                        )),
                    ),
            ));
            await inWorkspace(withAccessRetry((accessToken) =>
                cloudApi.putRecoveryKeyPackage(
                    $appState.cloudBaseUrl,
                    redeemed.space_id,
                    redeemed.key_epoch,
                    recoveryPackage,
                    accessToken,
                ),
            ));
            let decryptedInviteNote = "";
            if (redeemed.encrypted_note && redeemed.encrypted_note.length > 0) {
                const decryptedBytes = await inWorkspace(unwrapBytesWithInviteCode(
                    redeemed.encrypted_note,
                    code,
                ));
                decryptedInviteNote = textDecoder.decode(decryptedBytes);
            }

            appState.update((state) => {
                const existingIndex = state.collections.findIndex(
                    (item) => item.id === redeemed.space_id,
                );
                if (existingIndex >= 0) {
                    const updated = [...state.collections];
                    updated[existingIndex] = {
                        ...updated[existingIndex],
                        keyAvailable: true,
                        keyEpoch: redeemed.key_epoch,
                        role: redeemed.role,
                    };
                    return {
                        ...state,
                        collections: updated,
                    };
                }

                return {
                    ...state,
                    collections: [
                        ...state.collections,
                        {
                            id: redeemed.space_id,
                            name: `Shared ${redeemed.space_id.slice(0, 8)}`,
                            keyAvailable: true,
                            keyEpoch: redeemed.key_epoch,
                            role: redeemed.role,
                            syncedItems: 0,
                        },
                    ],
                };
            });
            notify(
                localized(
                    `Invite redeemed for space ${redeemed.space_id.slice(0, 8)}.`,
                    `Приглашение в пространство ${redeemed.space_id.slice(0, 8)} принято.`,
                ),
                { kind: "success", source: localized("Sharing", "Доступ") },
            );

            inviteCodeToRedeem = "";
            inviteRedeemedNote = decryptedInviteNote;
            // The other tabs, and the catalog of this one, learn of the space.
            spacesChangedHere();
        } catch (error) {
            const message =
                error instanceof Error ? error.message : String(error);
            setNotice(`${localized("Invite redemption failed", "Не удалось принять приглашение")}: ${message}`);
        } finally {
            clearLoading();
        }
    };

    $: if (!selectedCollectionId && $appState.collections.length > 0) {
        selectedCollectionId = $appState.collections[0].id;
    }
    $: selectedCollection = $appState.collections.find(
        (collection) => collection.id === selectedCollectionId,
    );
    $: canWriteSelectedCollection = Boolean(
        selectedCollection &&
        selectedCollection.keyAvailable &&
        selectedCollection.role !== "reader",
    );
    // Only the spaces of the catalog: the engine also keeps the edits of spaces the
    // account left or trashed.
    $: visibleItems = pimItems.filter((item) =>
        $appState.collections.some((collection) => collection.id === item.spaceId),
    );
    $: visibleDeletedItems = deletedItems.filter((item) =>
        $appState.collections.some((collection) => collection.id === item.spaceId),
    );
    $: requestedSpaceId = $page.url.searchParams.get("space") ?? "";
    $: if (
        view === "spaces" &&
        $appState.collections.length === 0 &&
        !suggestedPersonalSpace
    ) {
        collectionName = localized("Personal", "Личное");
        suggestedPersonalSpace = true;
    }
    $: if (
        view === "sharing" &&
        requestedSpaceId &&
        $appState.collections.some((collection) => collection.id === requestedSpaceId)
    ) {
        selectedCollectionId = requestedSpaceId;
    }

    onMount(() => {
        const isCurrent = captureWorkspaceLifetime();
        isWorkspaceCurrent = isCurrent;
        deviceAuthorizationCode =
            new URLSearchParams(window.location.search)
                .get("device_code")
                ?.trim()
                .toUpperCase() ?? "";
        stopManualSyncRegistration = registerManualSync(() => {
            void syncNow();
        });
        window.addEventListener("online", onOnline);
        window.addEventListener("pageshow", onPageShow);
        void startEngine().catch((error) => {
            if (isCurrent()) setNotice(engineErrorText(error, $locale), { kind: "error" });
        });
    });

    onDestroy(() => {
        workspaceDestroyed = true;
        if (catalogRetry) clearTimeout(catalogRetry);
        stopManualSyncRegistration();
        if (typeof window !== "undefined") {
            window.removeEventListener("online", onOnline);
            window.removeEventListener("pageshow", onPageShow);
        }
        const client = engine;
        engine = null;
        if (client) {
            if (currentEngine() === client) setCurrentEngine(null);
            // After a sign-out this does nothing more.
            void client.close();
        }
    });
</script>

{#if engineUnresponsive}
    <p class="mb-4 border-l-4 border-gold bg-sand/45 p-3 text-sm text-slate" role="status">
        {UNRESPONSIVE_TEXT[$locale]}
    </p>
{/if}

{#if deviceAuthorizationCode}
    <Card>
        <h2 class="font-heading text-xl font-semibold text-slate">
            {$locale === "ru" ? "Подтвердить Kamori на компьютере" : "Authorize Kamori Desktop"}
        </h2>
        <p class="mt-2 text-sm text-slate/80">
            {$locale === "ru" ? "Убедитесь, что этот же код показан в приложении для компьютера:" : "Confirm that this code is also shown in your desktop app:"}
            <strong>{deviceAuthorizationCode}</strong>.
        </p>
        <div class="mt-3 flex gap-2">
            <Button
                on:click={approveDeviceAuthorization}
                disabled={loadingAction === "device-authorization"}
            >
                {loadingAction === "device-authorization"
                    ? ($locale === "ru" ? "Подтверждаем…" : "Approving...")
                    : t("Approve Desktop")}
            </Button>
            <Button variant="secondary" on:click={clearDeviceAuthorizationQuery}>
                {t("Cancel")}
            </Button>
        </div>
    </Card>
{/if}

{#if $appState.collections.length === 0 && $syncState.lastSuccessAt === null}
    <Card>
        <p class="text-xs font-semibold uppercase tracking-[0.18em] text-moss">
            {$locale === "ru" ? "Зашифрованные данные" : "Encrypted data"}
        </p>
        <h1 class="mt-2 font-heading text-2xl font-semibold text-slate">
            {$syncState.phase === "offline"
                ? ($locale === "ru" ? "Нет подключения к сети" : "You are offline")
                : $syncState.phase === "error"
                    ? ($locale === "ru" ? "Не удалось загрузить пространства" : "Spaces could not be loaded")
                    : ($locale === "ru" ? "Загружаем пространства…" : "Loading your spaces…")}
        </h1>
        {#if $syncState.error}
            <p class="mt-3 text-sm text-coral" role="alert">{$syncState.error}</p>
        {/if}
        {#if $syncState.phase === "offline" || $syncState.phase === "error"}
            <div class="mt-4">
                <Button on:click={syncNow}>{$locale === "ru" ? "Повторить" : "Retry"}</Button>
            </div>
        {/if}
    </Card>
{:else if $appState.collections.length === 0 && view !== "spaces" && view !== "sharing" && view !== "trash"}
    <Card>
        <p class="text-xs font-semibold uppercase tracking-[0.18em] text-moss">
            {$locale === "ru" ? "Первый шаг" : "First step"}
        </p>
        <h1 class="mt-2 font-heading text-2xl font-semibold text-slate">
            {$locale === "ru" ? "Создайте первое пространство" : "Create your first space"}
        </h1>
        <p class="mt-3 max-w-2xl text-sm leading-6 text-slate/75">
            {$locale === "ru"
                ? "Пространство хранит ваши задачи, события и контакты и определяет, кому разрешён доступ. Только после его создания можно добавлять данные."
                : "A space stores your tasks, events, and contacts and defines who may access them. Create one before adding data."}
        </p>
        <a
            class="mt-5 inline-flex bg-slate px-4 py-2.5 text-sm font-semibold text-white hover:bg-moss"
            href="/app/spaces"
        >{$locale === "ru" ? "Создать личное пространство →" : "Create personal space →"}</a>
    </Card>
{:else}
<div class="space-y-4">
    {#if view === "today"}
    <Card>
        <p class="text-xs font-semibold uppercase tracking-[0.18em] text-moss">
            {$locale === "ru" ? "Сегодня" : "Today"}
        </p>
        <h1 class="mt-2 font-heading text-2xl font-semibold text-slate">
            {$locale === "ru"
                ? `Здравствуйте, ${$appState.currentUsername}`
                : `Hello, ${$appState.currentUsername}`}
        </h1>
        <div class="mt-5 grid gap-3 sm:grid-cols-3">
            <a class="border border-slate/15 bg-white/70 p-4 hover:bg-sand/40" href="/app/tasks">
                <strong class="block text-2xl text-slate">{visibleItems.filter((item) => item.kind === "task" && !item.completed).length}</strong>
                <span class="text-sm text-slate/65">{$locale === "ru" ? "открытых задач" : "open tasks"}</span>
            </a>
            <a class="border border-slate/15 bg-white/70 p-4 hover:bg-sand/40" href="/app/calendar">
                <strong class="block text-2xl text-slate">{visibleItems.filter((item) => item.kind === "calendar_event").length}</strong>
                <span class="text-sm text-slate/65">{$locale === "ru" ? "событий" : "events"}</span>
            </a>
            <a class="border border-slate/15 bg-white/70 p-4 hover:bg-sand/40" href="/app/contacts">
                <strong class="block text-2xl text-slate">{visibleItems.filter((item) => item.kind === "contact").length}</strong>
                <span class="text-sm text-slate/65">{$locale === "ru" ? "контактов" : "contacts"}</span>
            </a>
        </div>
        <div class="mt-4">
            <Button on:click={syncNow} disabled={loadingAction === "sync-now"}>
                {loadingAction === "sync-now" ? t("Syncing...") : t("Sync Now")}
            </Button>
        </div>
    </Card>
    {/if}

    {#if view === "spaces"}
    <Card>
        <h2 class="font-heading text-xl font-semibold text-slate">
            {t("Spaces")}
        </h2>
        <p class="mt-2 max-w-2xl text-sm text-slate/70">
            {$locale === "ru"
                ? "Пространство — независимая граница шифрования и совместного доступа для задач, календаря и контактов."
                : "A space is an independent encryption and sharing boundary for tasks, calendar events, and contacts."}
        </p>
        <a
            class="mt-3 inline-flex text-sm font-semibold text-slate underline underline-offset-2"
            href="/app/sharing"
        >{$locale === "ru" ? "Принять код приглашения →" : "Redeem invite code →"}</a>
        <div class="mt-3 space-y-2">
            <Input bind:value={collectionName} placeholder={t("Space name")} />
            <Button on:click={createCollection}>{t("Create Space")}</Button>
            {#if collectionFormError}
                <p class="text-sm text-coral" role="alert">{collectionFormError}</p>
            {/if}
        </div>

        <div class="mt-4 space-y-2">
            {#if $appState.collections.length === 0}
                <p class="text-sm text-slate/70">{t("No spaces yet.")}</p>
            {:else}
                {#each $appState.collections as collection}
                    <div
                        class="rounded-xl border border-slate/15 bg-white/70 p-3"
                        data-space-id={collection.id}
                    >
                        <p class="font-semibold text-slate">
                            {collection.name}
                        </p>
                        <p class="text-xs text-slate/65 break-all">
                            {collection.id}
                        </p>
                        <p class="mt-1 text-xs text-slate/65">
                            {collection.keyAvailable
                                ? `Key epoch ${collection.keyEpoch}`
                                : t("Approval required on another device")}
                        </p>
                        {#if collection.role === "owner"}
                        <div class="mt-2 flex flex-wrap gap-2">
                            <a
                                class="inline-flex border border-slate/20 px-3 py-2 text-xs font-semibold text-slate hover:bg-sand/50"
                                href={`/app/sharing?space=${encodeURIComponent(collection.id)}`}
                            >{$locale === "ru" ? "Участники и доступ" : "Members and access"}</a>
                            <Button
                                variant="danger"
                                on:click={() =>
                                    requestCollectionDelete(collection.id)}
                            >
                                {t("Delete")}
                            </Button>
                        </div>
                        {/if}
                    </div>
                {/each}
            {/if}
        </div>

        {#if trashedCollections.length > 0}
            <div class="mt-5 border-t border-slate/15 pt-4">
                <p class="text-xs font-semibold uppercase tracking-wide text-slate/70">
                    {t("Trash · retained for 30 days")}
                </p>
                <div class="mt-2 space-y-2">
                    {#each trashedCollections as collection}
                        <div class="rounded-xl border border-slate/15 bg-white/70 p-3">
                            <p class="font-semibold text-slate">{collection.name}</p>
                            <Button
                                variant="ghost"
                                on:click={() => restoreCollection(collection.id)}
                                disabled={loadingAction === `space-restore-${collection.id}`}
                            >{t("Restore")}</Button>
                        </div>
                    {/each}
                </div>
            </div>
        {/if}
    </Card>
    {/if}

    {#if view === "tasks"}
    <Card>
        <TaskWorkspace
            spaces={$appState.collections}
            bind:selectedSpaceId={selectedCollectionId}
            canWrite={canWriteSelectedCollection}
            items={visibleItems}
            busy={loadingAction}
            onSave={(item: MaterializedPimItem | undefined, fields: Record<string, PimValue>, attempt?: string) => savePimItem("task", item, fields, attempt)}
            onToggle={setTaskCompleted}
            onDelete={deletePimItem}
        />
    </Card>
    {/if}

    {#if view === "calendar"}
    <Card>
        <CalendarWorkspace
            spaces={$appState.collections}
            bind:selectedSpaceId={selectedCollectionId}
            canWrite={canWriteSelectedCollection}
            items={visibleItems}
            busy={loadingAction}
            onSave={(item: MaterializedPimItem | undefined, fields: Record<string, PimValue>, attempt?: string) => savePimItem("calendar_event", item, fields, attempt)}
            onDelete={deletePimItem}
        />
    </Card>
    {/if}

    {#if view === "contacts"}
    <Card>
        <ContactsWorkspace
            spaces={$appState.collections}
            bind:selectedSpaceId={selectedCollectionId}
            canWrite={canWriteSelectedCollection}
            items={visibleItems}
            busy={loadingAction}
            onSave={(item: MaterializedPimItem | undefined, fields: Record<string, PimValue>, attempt?: string) => savePimItem("contact", item, fields, attempt)}
            onDelete={deletePimItem}
        />
    </Card>
    {/if}

    {#if view === "trash"}
    <Card>
        <TrashWorkspace
            spaces={$appState.collections}
            items={visibleDeletedItems}
            busy={loadingAction}
            onRestore={restorePimItem}
        />
    </Card>
    {/if}

    {#if view === "sharing"}
    <Card>
        <h2 class="font-heading text-xl font-semibold text-slate">
            {t("Invite Codes")}
        </h2>
        <p class="mt-2 text-xs text-slate/70">
            {$locale === "ru" ? "Принять код могут только зарегистрированные пользователи Kamori." : "Only users already registered on Kamori can redeem invite codes."}
        </p>
        <p class="mt-1 text-xs text-slate/70">
            {$locale === "ru" ? "Ключ пространства шифруется и расшифровывается на клиенте; сервер хранит только непрозрачные байты." : "The space key is wrapped and unwrapped on the client; the server stores opaque bytes only."}
        </p>
        <div class="mt-3 rounded-xl border border-slate/15 bg-white/70 p-3">
            <p
                class="text-xs font-semibold uppercase tracking-wide text-slate/70"
            >
                {$locale === "ru" ? "Как работают коды" : "How invite codes work"}
            </p>
            <ol class="mt-2 space-y-1 text-xs text-slate/80">
                <li>1. {$locale === "ru" ? "Код создаётся локально и шифрует ключ пространства в браузере." : "The code is generated locally and encrypts the space key in your browser."}</li>
                <li>2. {$locale === "ru" ? "Сервер хранит хеш кода, зашифрованные данные, необязательную заметку и срок действия." : "The server stores the code hash, encrypted payload, optional note, and expiry."}</li>
                <li>3. {$locale === "ru" ? "Получатель вводит код и локально восстанавливает ключ пространства." : "The recipient enters the code and restores the space key locally."}</li>
                <li>4. {$locale === "ru" ? "Приглашение одноразовое и действует только до истечения срока." : "The invitation is single-use and expires."}</li>
            </ol>
        </div>

        <div class="mt-4 space-y-3">
            <p
                class="text-xs font-semibold uppercase tracking-wide text-slate/70"
            >
                {t("Generate")}
            </p>

            <select
                class="w-full rounded-xl border border-slate/20 bg-white px-3 py-2 text-sm text-slate outline-none"
                bind:value={selectedCollectionId}
            >
                {#if $appState.collections.length === 0}
                    <option value="">{t("No spaces")}</option>
                {:else}
                    {#each $appState.collections as collection}
                        <option value={collection.id}>{collection.name}</option>
                    {/each}
                {/if}
            </select>

            {#if !selectedCollection}
                <p class="border-l-4 border-gold bg-sand/45 p-3 text-sm text-slate">
                    {$locale === "ru" ? "Создайте пространство, чтобы приглашать участников. Принять чужой код можно ниже." : "Create a space before inviting members. You can still redeem someone else's code below."}
                </p>
            {:else if selectedCollection.role !== "owner"}
                <p class="border-l-4 border-gold bg-sand/45 p-3 text-sm text-slate">
                    {$locale === "ru" ? "Только владелец пространства может создавать приглашения." : "Only the space owner can create invitations."}
                </p>
            {/if}

            <select
                class="w-full rounded-xl border border-slate/20 bg-white px-3 py-2 text-sm text-slate outline-none"
                aria-label="Invite role"
                bind:value={inviteRole}
            >
                <option value="editor">{t("Read and Edit")}</option>
                <option value="reader">{t("Read only")}</option>
            </select>

            <select
                class="w-full rounded-xl border border-slate/20 bg-white px-3 py-2 text-sm text-slate outline-none"
                aria-label="Invite expiry"
                bind:value={inviteTtlMinutes}
            >
                {#each inviteTtlOptions as option}
                    <option value={String(option.value)}>{option[$locale]}</option>
                {/each}
            </select>

            <Input
                bind:value={inviteNotePlaintext}
                placeholder={t("Optional encrypted note for recipient")}
            />

            <Button
                on:click={issueInviteCode}
                disabled={loadingAction === "invite-generate" || selectedCollection?.role !== "owner"}
            >
                {loadingAction === "invite-generate"
                    ? t("Generating...")
                    : t("Generate Invite Code")}
            </Button>

            {#if inviteCodeIssued}
                <p
                    class="rounded-xl border border-slate/15 bg-surface px-3 py-2 text-sm font-semibold text-slate"
                >
                    {inviteCodeIssued}
                </p>
            {/if}

            {#if selectedCollectionId && (spaceMembers[selectedCollectionId] ?? []).some((member) => member.role !== "owner")}
                <div class="border-t border-slate/15 pt-3">
                    <p class="text-xs font-semibold uppercase tracking-wide text-slate/70">
                        {localized("Current access", "Текущий доступ")}
                    </p>
                    <div class="mt-2 space-y-2">
                        {#each (spaceMembers[selectedCollectionId] ?? []).filter((member) => member.role !== "owner") as member}
                            <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-sand/50 p-2">
                                <span class="text-xs text-slate">
                                    {member.username} · {t(member.role === "editor" ? "Read and Edit" : "Read only")}
                                </span>
                                <Button
                                    variant="danger"
                                    on:click={() => {
                                        const collection = $appState.collections.find((item) => item.id === selectedCollectionId);
                                        if (collection) void revokeSpaceMember(collection, member);
                                    }}
                                    disabled={loadingAction === `member-revoke-${selectedCollectionId}-${member.user_id}`}
                                >
                                    {localized("Remove access", "Отозвать доступ")}
                                </Button>
                            </div>
                        {/each}
                    </div>
                </div>
            {/if}

            <p
                class="pt-3 text-xs font-semibold uppercase tracking-wide text-slate/70"
            >
                {t("Redeem")}
            </p>
            <Input
                bind:value={inviteCodeToRedeem}
                placeholder="ABCD-EFGH-JKLM-NPQR"
            />
            <Button
                variant="secondary"
                on:click={redeemInviteCode}
                disabled={loadingAction === "invite-redeem"}
            >
                {loadingAction === "invite-redeem"
                    ? t("Redeeming...")
                    : t("Redeem Code")}
            </Button>

            {#if inviteRedeemedNote}
                <div
                    class="rounded-xl border border-slate/15 bg-white/70 p-3 text-sm text-slate/85"
                >
                    <p
                        class="text-xs font-semibold uppercase tracking-wide text-slate/70"
                    >
                        {t("Invite Note")}
                    </p>
                    <p class="mt-1 whitespace-pre-wrap">{inviteRedeemedNote}</p>
                </div>
            {/if}
        </div>
    </Card>
    {/if}
</div>
{/if}

<Modal
    open={deleteModalOpen}
    title={t("Delete Space")}
    onClose={() => (deleteModalOpen = false)}
>
    <div class="space-y-3">
        <p class="text-sm text-slate">
            {$locale === "ru" ? "Переместить пространство в корзину? Зашифрованную историю можно восстановить в течение 30 дней." : "Move this space to trash? Its encrypted history can be restored for 30 days."}
        </p>
        <div class="flex gap-2">
            <Button variant="ghost" on:click={() => (deleteModalOpen = false)}
                >{t("Cancel")}</Button
            >
            <Button
                variant="danger"
                on:click={deleteCollection}
                disabled={loadingAction === "space-delete"}
            >{t("Move to Trash")}</Button>
        </div>
    </div>
</Modal>
