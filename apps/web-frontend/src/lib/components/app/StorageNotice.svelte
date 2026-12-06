<script lang="ts">
    /**
     * What the user must know about the browser's storage of Kamori's data.
     *
     * - The browser refused persistent storage (`navigator.storage.persist()`): it may
     *   delete the data when it runs short of space. The warning shows from the start,
     *   before anything is saved, until the first save of this page.
     * - This window has no storage the engine can use (`storage_unavailable`, as in a
     *   private window): the message takes the place of the data screen. Nothing is
     *   kept in memory instead.
     */
    import { onMount } from "svelte";
    import Card from "#lib/components/ui/Card.svelte";
    import { locale } from "#lib/i18n.ts";
    import { STORAGE_UNAVAILABLE_TEXT } from "#lib/sync/engineText.ts";

    /** The engine answered `storage_unavailable`. */
    export let unavailable = false;
    /** This page has saved an edit: the warning has been seen before it. */
    export let saved = false;

    const copies = {
        en: {
            mayDelete: "This browser may delete Kamori data on this device when it runs short of space. Edits not yet sent to the server could be lost.",
            unavailableTitle: "Kamori cannot keep data in this window",
            unavailable: STORAGE_UNAVAILABLE_TEXT.en,
        },
        ru: {
            mayDelete: "Браузер может удалить данные Kamori на этом устройстве, когда ему не хватит места. Правки, ещё не отправленные на сервер, могут потеряться.",
            unavailableTitle: "Kamori не может хранить данные в этом окне",
            unavailable: STORAGE_UNAVAILABLE_TEXT.ru,
        },
    } as const;
    $: copy = copies[$locale];

    /** The browser did not grant persistent storage. */
    let refused = false;

    /**
     * Asks for persistent storage unless the browser has granted it already. Not awaited
     * by anything: a browser may ask the user first.
     */
    const askToPersist = async () => {
        const storage = typeof navigator === "undefined" ? undefined : navigator.storage;
        try {
            if (!storage?.persist) {
                refused = true;
                return;
            }
            if (storage.persisted && (await storage.persisted())) return;
            refused = !(await storage.persist());
        } catch {
            refused = true;
        }
    };

    onMount(() => {
        void askToPersist();
    });
</script>

{#if unavailable}
    <Card>
        <div role="alert">
            <h1 class="font-heading text-2xl font-semibold text-slate">{copy.unavailableTitle}</h1>
            <p class="mt-3 max-w-2xl text-sm leading-6 text-slate/80">{copy.unavailable}</p>
        </div>
    </Card>
{:else if refused && !saved}
    <p class="mb-4 border-l-4 border-gold bg-sand/45 p-3 text-sm text-slate" role="status" data-storage-warning>{copy.mayDelete}</p>
{/if}
