import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:kamori_mobile/src/services/token_storage_service.dart';

/// The queue of sign-outs the server did not confirm, as the secure storage keeps it.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  setUp(() => FlutterSecureStorage.setMockInitialValues({}));

  List<String> tokens(List<PendingRefreshRevocation> queue) =>
      [for (final entry in queue) entry.refreshToken];

  test('queued sign-outs are kept together and taken off one by one',
      () async {
    final storage = SecureRefreshTokenStorage();
    expect(await storage.readQueuedRevocations(), isEmpty);

    await storage.queueRevocation(
        cloudBaseUrl: 'https://a.example', refreshToken: 's1');
    await storage.queueRevocation(
        cloudBaseUrl: 'https://b.example', refreshToken: 's2');
    final queue = await SecureRefreshTokenStorage().readQueuedRevocations();
    expect(tokens(queue), ['s1', 's2']);
    expect(queue.last.cloudBaseUrl, 'https://b.example');

    await storage.deleteQueuedRevocation(refreshToken: 's1');
    expect(tokens(await storage.readQueuedRevocations()), ['s2']);
    await storage.deleteQueuedRevocation(refreshToken: 's2');
    expect(await storage.readQueuedRevocations(), isEmpty);
  });

  test('a queue that cannot be read is empty, not an error', () async {
    FlutterSecureStorage.setMockInitialValues(
        {'kamori.pending_revocations.v2': '{"not": "a list"}'});
    expect(await SecureRefreshTokenStorage().readQueuedRevocations(), isEmpty);
  });
}
