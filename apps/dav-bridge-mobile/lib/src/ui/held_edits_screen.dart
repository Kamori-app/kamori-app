import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:dav_bridge_mobile/src/i18n/app_localizations.dart';
import 'package:dav_bridge_mobile/src/models/bridge_models.dart';
import 'package:dav_bridge_mobile/src/state/bridge_controller.dart';

/// The words for why a space stopped syncing.
String stopReasonText(BuildContext context, SyncStopReason reason) =>
    context.strings.text('stopReason.${reason.wireName}');

/// The edits of one space that are not being sent, with what the user can do about them.
class HeldEditsScreen extends ConsumerStatefulWidget {
  const HeldEditsScreen({super.key, required this.spaceId});

  final String spaceId;

  @override
  ConsumerState<HeldEditsScreen> createState() => _HeldEditsScreenState();
}

class _HeldEditsScreenState extends ConsumerState<HeldEditsScreen> {
  // One action at a time: its buttons wait until the list was read again.
  bool _working = false;

  Future<void> _run(Future<void> Function() action) async {
    setState(() => _working = true);
    try {
      await action();
    } finally {
      if (mounted) setState(() => _working = false);
    }
  }

  Future<void> _confirmDelete(HeldEdit edit) async {
    final strings = context.strings;
    final title =
        edit.title.isEmpty ? strings.text('heldEditUntitled') : edit.title;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: Text(strings.text('deleteEditTitle')),
        content: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(strings.format('deleteEditBody', {'title': title})),
              if (edit.dependents > 0) ...[
                const SizedBox(height: 8),
                Text(strings.plural('deleteEditDependents', edit.dependents)),
              ],
            ],
          ),
        ),
        actions: [
          // Cancel is what a tap on the button that is in focus does.
          FilledButton(
            autofocus: true,
            onPressed: () => Navigator.pop(dialogContext, false),
            child: Text(strings.text('cancel')),
          ),
          TextButton(
            onPressed: () => Navigator.pop(dialogContext, true),
            child: Text(strings.text('delete')),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    await _run(
      () =>
          ref.read(bridgeControllerProvider.notifier).discardBlockedEdit(edit),
    );
  }

  @override
  Widget build(BuildContext context) {
    final state = ref.watch(bridgeControllerProvider);
    final strings = context.strings;
    final edits = state.heldEdits
        .where((edit) => edit.spaceId == widget.spaceId)
        .toList(growable: false);
    final status = state.spaceStatuses
        .where((value) => value.spaceId == widget.spaceId)
        .firstOrNull;
    // The key of a space that is gone is gone with its name.
    final name = status?.available == false
        ? null
        : state.collections
            .where((collection) => collection.id == widget.spaceId)
            .firstOrNull
            ?.name;
    final canRetry = edits.any((edit) => edit.state == HeldEditState.blocked);

    return Scaffold(
      appBar: AppBar(title: Text(strings.text('heldEditsTitle'))),
      body: SafeArea(
        child: ListView(
          padding: const EdgeInsets.all(16),
          children: [
            if (state.error case final error?) ...[
              Card(
                color: Theme.of(context).colorScheme.errorContainer,
                child: Padding(
                  padding: const EdgeInsets.all(12),
                  child: Text(error),
                ),
              ),
              const SizedBox(height: 12),
            ],
            Text(
              name ?? strings.text('spaceUnavailable'),
              style: Theme.of(context).textTheme.titleMedium,
            ),
            if (canRetry) ...[
              const SizedBox(height: 8),
              Align(
                alignment: AlignmentDirectional.centerStart,
                child: OutlinedButton.icon(
                  onPressed: _working
                      ? null
                      : () => _run(
                            () => ref
                                .read(bridgeControllerProvider.notifier)
                                .releaseBlockedEdits(widget.spaceId),
                          ),
                  icon: const Icon(Icons.refresh),
                  label: Text(strings.text('retry')),
                ),
              ),
            ],
            const SizedBox(height: 8),
            if (edits.isEmpty)
              Padding(
                padding: const EdgeInsets.only(top: 8),
                child: Text(strings.text('heldEditsEmpty')),
              )
            else
              for (final edit in edits)
                _HeldEditCard(
                  edit: edit,
                  onDelete: _working ? null : () => _confirmDelete(edit),
                ),
          ],
        ),
      ),
    );
  }
}

class _HeldEditCard extends StatelessWidget {
  const _HeldEditCard({required this.edit, required this.onDelete});

  final HeldEdit edit;
  final VoidCallback? onDelete;

  @override
  Widget build(BuildContext context) {
    final strings = context.strings;
    final waiting = edit.state == HeldEditState.waitingForKeys;
    final reason = waiting
        ? strings.text('holdWaitingForKeys')
        : strings.text('holdReason.${edit.reasonCode}') ==
                'holdReason.${edit.reasonCode}'
            ? strings.format('holdReasonUnknown', {'code': edit.reasonCode})
            : strings.text('holdReason.${edit.reasonCode}');
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            // Other people's words: plain text, never more than two lines.
            Text(
              edit.title.isEmpty
                  ? strings.text('heldEditUntitled')
                  : edit.title,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontWeight: FontWeight.w600),
            ),
            const SizedBox(height: 4),
            Text(
              strings.text(
                edit.deletesItem ? 'heldEditDeletion' : 'heldEditChange',
              ),
              style: Theme.of(context).textTheme.bodySmall,
            ),
            const SizedBox(height: 4),
            Text(reason),
            if (!waiting)
              Align(
                alignment: AlignmentDirectional.centerEnd,
                child: TextButton(
                  onPressed: onDelete,
                  child: Text(strings.text('deleteEdit')),
                ),
              ),
          ],
        ),
      ),
    );
  }
}
