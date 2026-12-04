import 'package:dav_bridge_mobile/src/rust/rust_bridge_frb.dart';
import 'package:dav_bridge_mobile/src/state/bridge_state.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

// Run with --dart-define=KAMORI_USE_MOCK_RUST=false on a real device or
// emulator: the relative cache path must work in the app's own data folder.
void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('configureSync opens the default cache twice', (tester) async {
    final bridge = FrbRustBridgeApi();
    final lease = await bridge.acquireSessionLease();
    try {
      for (var i = 0; i < 2; i++) {
        await bridge.configureSync(
          cloudBaseUrl: 'http://127.0.0.1:9',
          sqlitePath: kDefaultMobileSqlitePath,
          accessToken: 'synthetic-token',
          sqliteKey: List<int>.filled(32, 7),
          username: 'cache-path-test',
        );
      }
    } finally {
      lease.release();
    }
  });
}
