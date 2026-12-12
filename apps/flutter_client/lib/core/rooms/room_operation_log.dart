import 'dart:async';
import 'dart:io';

/// Append-only trace of room control operations, beside the per-room daemon
/// logs.
///
/// The startup trace records how the local daemon came up, but nothing recorded
/// which control-server operation a room action issued or what the server
/// answered. Without that, a generic "room operation failed" report cannot be
/// matched to a request.
///
/// The log is diagnostics only: writes are serialized, best effort, capped, and
/// never surface an error to the caller. It stays inert until the room runtime
/// directory exists, so tests and unstarted rooms do not touch the filesystem.
class RoomOperationLog {
  RoomOperationLog(this.file, {this.maxBytes = 512 * 1024});

  static const fileName = 'p2wlan-rooms.log';

  final File file;
  final int maxBytes;

  Future<void> _pending = Future<void>.value();

  void append(String line) {
    _pending = _pending.then((_) => _append(line)).catchError((Object _) {});
  }

  /// Completes once every queued line has been written; diagnostics and tests
  /// use it without changing the fire-and-forget call sites.
  Future<void> flush() => _pending;

  Future<void> _append(String line) async {
    if (!file.parent.existsSync()) return;
    final stamp = DateTime.now().toUtc().toIso8601String();
    final entry = '$stamp $line${Platform.lineTerminator}';
    if (file.existsSync() && file.lengthSync() + entry.length > maxBytes) {
      await file.writeAsString(entry, flush: false);
      return;
    }
    await file.writeAsString(entry, mode: FileMode.append, flush: false);
  }

  /// Line format shared by every recorded operation.
  static String describe(
    String method,
    List<String> segments, {
    required Duration elapsed,
    int? status,
    String? code,
    String? outcome,
  }) {
    final path = segments.map(Uri.encodeComponent).join('/');
    final detail = [
      if (status != null) 'status=$status',
      if (code != null && code.isNotEmpty) 'code=$code',
      if (outcome != null && outcome.isNotEmpty) 'outcome=$outcome',
      'elapsed=${elapsed.inMilliseconds}ms',
    ].join(' ');
    return '[room] $method /rooms${path.isEmpty ? '' : '/$path'} $detail';
  }
}
