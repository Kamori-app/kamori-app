import { mount } from "svelte";
import CalendarWorkspace from "../../../apps/web-frontend/src/lib/components/app/CalendarWorkspace.svelte";
import { setLocale } from "../../../apps/web-frontend/src/lib/i18n.ts";

// Mounts the calendar on events with the fields the core lists for them (the web
// reads no iCalendar text: `the_pim_corpus_reads_through_the_engine` checks that
// the engine lists exactly the corpus's fields).
window.openCalendar = (fieldSets) => mount(CalendarWorkspace, {
  target: document.body,
  props: {
    spaces: [{ id: "s", name: "Synthetic calendar" }], selectedSpaceId: "s", canWrite: true,
    items: fieldSets.map((fields, index) => ({ kind: "calendar_event", spaceId: "s", resourceId: `series-${index}`,
      projectionId: `series-${index}.ics`, headOperationId: `head-${index}`,
      title: fields.title.value, completed: false, conflict: false, fields })),
    onSave: async (item, fields) => { window.saved = { item, fields }; },
    onDelete: async item => { window.deleted = item; },
  },
});
window.setLocale = setLocale;
