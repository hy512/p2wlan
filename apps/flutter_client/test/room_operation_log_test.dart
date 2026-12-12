import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:p2wlan_flutter_client/core/rooms/room_operation_log.dart';

void main() {
  late Directory dir;

  setUp(() async {
    dir = await Directory.systemTemp.createTemp('room-op-log-');
  });

  tearDown(() async {
    if (dir.existsSync()) await dir.delete(recursive: true);
  });

  test('describe keeps the operation, status, code and elapsed time', () {
    final line = RoomOperationLog.describe(
      'POST',
      ['room-0123456789abcdef0123456789abcdef', 'device-access'],
      elapsed: const Duration(milliseconds: 42),
      status: 409,
      code: 'room_device_state_conflict',
    );

    expect(line, startsWith('[room] POST /rooms/'));
    expect(line, contains('/device-access '));
    expect(line, contains('status=409'));
    expect(line, contains('code=room_device_state_conflict'));
    expect(line, contains('elapsed=42ms'));
  });

  test('appends only after the room runtime directory exists', () async {
    final log = RoomOperationLog(
      File('${dir.path}/rooms/log/p2wlan-rooms.log'),
    );

    log.append('[room] GET /rooms status=200 elapsed=1ms');
    await log.flush();
    expect(log.file.existsSync(), isFalse);

    await log.file.parent.create(recursive: true);
    log.append('[room] GET /rooms status=200 elapsed=1ms');
    await log.flush();

    expect(log.file.readAsStringSync(), contains('status=200'));
  });

  test('rewrites instead of growing past the size cap', () async {
    final file = File('${dir.path}/p2wlan-rooms.log');
    final log = RoomOperationLog(file, maxBytes: 200);
    await file.writeAsString('x' * 180);

    log.append('[room] GET /rooms status=200 elapsed=1ms');
    await log.flush();

    final content = file.readAsStringSync();
    expect(content.length, lessThan(220));
    expect(content, isNot(startsWith('x' * 180)));
    expect(content, contains('[room] GET /rooms'));
  });
}
