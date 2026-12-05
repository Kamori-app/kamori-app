<script lang="ts">
  import { createEventDispatcher } from 'svelte';
  import Button from './ui/Button.svelte';
  import Modal from './ui/Modal.svelte';
  import { api, describeError, type HeldEditView } from '../tauri';
  import { locale } from '../i18n';

  /** The edits that are not being sent, oldest first. */
  export let edits: HeldEditView[] = [];

  /** Said after every action that changed what the desktop holds, so the page reads it again. */
  const dispatch = createEventDispatcher<{ changed: void }>();

  const copies = {
    en: {
      title: 'Edits not sent', empty: 'No edits are held', change: 'Change', deletion: 'Deletion', untitled: 'Untitled', unavailable: 'Space unavailable',
      retry: 'Retry', retrying: 'Retrying…', deleteEdit: 'Delete edit', cancel: 'Cancel', deleteTitle: 'Delete this edit?',
      deleteBody: ['The edit “', '” will be deleted from this computer only. It was never saved on the server.'],
      dependents: { one: 'One more edit made from it will be deleted too.', other: '{n} more edits made from it will be deleted too.' } as Partial<Record<string, string>>,
      waitingForKeys: 'The keys of the space changed before this edit was sent. It stays on this computer.',
      reasonUnknown: (code: string) => `The server refused the edit (code: ${code})`,
      reasons: {
        space_read_only: 'You can only read this space',
        space_membership_ended: 'You are no longer a member of this space',
        space_trashed: 'The space is in the trash',
        forbidden: 'You are not allowed to change this space',
        quota_exceeded: 'The limit of the space was reached',
        conflict: 'The server found the edit in conflict',
        device_revoked: 'This device was removed from the account',
        operation_id_conflict: 'The server already holds another edit with the same id',
        invalid_request: 'The server did not accept the request',
        payload_too_large: 'The edit is too large',
      } as Partial<Record<string, string>>,
      general: (code: string) => `Something went wrong (code ${code}).`,
      errors: {
        edit_not_discarded: 'The edit could not be deleted: it is not blocked any more.',
        session_ended: 'Your session has ended. Sign in again.',
      } as Partial<Record<string, string>>,
    },
    ru: {
      title: 'Неотправленные правки', empty: 'Задержанных правок нет', change: 'Изменение', deletion: 'Удаление', untitled: 'Без названия', unavailable: 'Пространство недоступно',
      retry: 'Повторить', retrying: 'Повторяем…', deleteEdit: 'Удалить правку', cancel: 'Отмена', deleteTitle: 'Удалить правку?',
      deleteBody: ['Правка «', '» будет удалена только с этого компьютера. Она не была сохранена на сервере.'],
      dependents: {
        one: 'Вместе с ней будет удалена ещё {n} правка, сделанная на её основе.',
        few: 'Вместе с ней будут удалены ещё {n} правки, сделанные на её основе.',
        many: 'Вместе с ней будут удалены ещё {n} правок, сделанных на её основе.',
        other: 'Вместе с ней будут удалены ещё {n} правок, сделанных на её основе.',
      } as Partial<Record<string, string>>,
      waitingForKeys: 'Ключи пространства сменились, пока правка не была отправлена. Она остаётся на этом компьютере.',
      reasonUnknown: (code: string) => `Сервер отклонил правку (код: ${code})`,
      reasons: {
        space_read_only: 'Вам разрешено только читать это пространство',
        space_membership_ended: 'Вы больше не участник этого пространства',
        space_trashed: 'Пространство в корзине',
        forbidden: 'Вам нельзя менять это пространство',
        quota_exceeded: 'Достигнут лимит пространства',
        conflict: 'Сервер счёл правку конфликтующей',
        device_revoked: 'Это устройство отключено от аккаунта',
        operation_id_conflict: 'Сервер уже хранит другую правку с таким же номером',
        invalid_request: 'Сервер не принял запрос',
        payload_too_large: 'Правка слишком большая',
      } as Partial<Record<string, string>>,
      general: (code: string) => `Что-то пошло не так (код ${code}).`,
      errors: {
        edit_not_discarded: 'Правку не удалось удалить: она больше не заблокирована.',
        session_ended: 'Сеанс завершён. Войдите снова.',
      } as Partial<Record<string, string>>,
    },
  } as const;
  $: copy = copies[$locale];

  /** The title as the user wrote it, without the marks that turn the text around. */
  const clean = (title: string) =>
    title.replace(/[‪-‮⁦-⁩]/g, '').replace(/\s+/g, ' ').trim();
  const shown = (title: string) => {
    const text = [...clean(title)];
    if (text.length === 0) return copy.untitled;
    return text.length > 100 ? `${text.slice(0, 100).join('').trimEnd()}…` : text.join('');
  };

  const dependentsText = (count: number) => {
    const form = new Intl.PluralRules($locale).select(count);
    return (copy.dependents[form] ?? copy.dependents.other ?? '').replace('{n}', String(count));
  };

  const reasonText = (edit: HeldEditView) =>
    copy.reasons[edit.reason_code] ?? copy.reasonUnknown(edit.reason_code);

  let working = false;
  let retrying: string | null = null;
  let failure = '';
  let toDelete: HeldEditView | null = null;

  const run = async (action: () => Promise<unknown>) => {
    working = true;
    failure = '';
    try {
      await action();
    } catch (error) {
      failure = describeError(error, copy.errors, copy.general);
    } finally {
      working = false;
      retrying = null;
      // The edit may be gone or blocked again whatever happened.
      dispatch('changed');
    }
  };

  const retry = (edit: HeldEditView) => {
    retrying = edit.space_id;
    return run(() => api.retrySpace(edit.space_id));
  };

  const confirmDelete = async () => {
    const edit = toDelete;
    toDelete = null;
    if (edit) await run(() => api.discardEdit(edit.space_id, edit.operation_id));
  };

  const focusOnOpen = (node: HTMLElement) => {
    node.focus();
  };
</script>

<section aria-labelledby="held-edits-title" class="mt-8">
  <h2 id="held-edits-title" class="font-heading text-xl font-semibold text-slate">{copy.title}</h2>

  {#if failure}
    <p role="alert" class="mt-3 rounded-xl bg-red-50 p-3 text-sm text-red-800">{failure}</p>
  {/if}

  {#if edits.length === 0}
    <p class="mt-3 text-sm text-slate/70">{copy.empty}</p>
  {:else}
    <ul class="mt-3 space-y-3">
      {#each edits as edit (edit.operation_id)}
        <li class="border border-slate/20 bg-paper/90 p-4">
          <p class="text-xs uppercase tracking-wide text-slate/60">{edit.space_name || copy.unavailable}</p>
          <p class="mt-1 font-semibold text-slate"><bdi>{shown(edit.title)}</bdi></p>
          <p class="text-sm text-slate/70">{edit.deletes_item ? copy.deletion : copy.change}</p>
          {#if edit.state === 'waiting_for_keys'}
            <!-- Nothing can be done with it here: it waits for keys, and it is not lost. -->
            <p class="mt-2 text-sm text-slate">{copy.waitingForKeys}</p>
          {:else}
            <p class="mt-2 text-sm text-slate">{reasonText(edit)}</p>
            <div class="mt-3 flex flex-wrap gap-2">
              <Button variant="secondary" disabled={working} on:click={() => retry(edit)}>
                {retrying === edit.space_id ? copy.retrying : copy.retry}
              </Button>
              <Button variant="ghost" disabled={working} on:click={() => (toDelete = edit)}>{copy.deleteEdit}</Button>
            </div>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>

<Modal open={toDelete !== null} title={copy.deleteTitle} onClose={() => (toDelete = null)}>
  {#if toDelete}
    <div class="space-y-3">
      <p class="text-sm text-slate">{copy.deleteBody[0]}<bdi>{shown(toDelete.title)}</bdi>{copy.deleteBody[1]}</p>
      {#if toDelete.dependents > 0}
        <p class="text-sm text-slate">{dependentsText(toDelete.dependents)}</p>
      {/if}
      <div class="flex flex-wrap gap-2">
        <!-- The default action: Enter or Escape keeps the edit. -->
        <button
          type="button"
          use:focusOnOpen
          class="border border-slate/20 bg-white/70 px-4 py-2 text-sm font-semibold text-slate transition hover:bg-white"
          on:click={() => (toDelete = null)}
        >
          {copy.cancel}
        </button>
        <Button variant="secondary" on:click={confirmDelete}>{copy.deleteEdit}</Button>
      </div>
    </div>
  {/if}
</Modal>
