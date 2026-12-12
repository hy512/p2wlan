import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:p2wlan_flutter_client/core/network/bundled_trust_roots.dart';

/// SHA-256 fingerprints of the DER bodies, as printed by
/// `openssl x509 -in <pem> -noout -fingerprint -sha256`.
const _expectedFingerprints = <String, String>{
  'assets/certs/isrg-root-x1.pem':
      '96:BC:EC:06:26:49:76:F3:74:60:77:9A:CF:28:C5:A7:'
          'CF:E8:A3:C0:AA:E1:1A:8F:FC:EE:05:C0:BD:DF:08:C6',
  'assets/certs/isrg-root-x2.pem':
      '69:72:9B:8E:15:A8:6E:FC:17:7A:57:AF:B7:17:1D:FC:'
          '64:AD:D2:8C:2F:CA:8C:F1:50:7E:34:45:3C:CB:14:70',
};

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('bundled roots load into an empty security context', () async {
    final context = SecurityContext(withTrustedRoots: false);
    await addBundledTrustRoots(context);
    // A second install must not throw: Dart appends certificates to the
    // existing store, so callers may add these after the system roots loaded.
    await addBundledTrustRoots(context);
  });

  test('bundled roots keep their expected fingerprints', () async {
    for (final entry in _expectedFingerprints.entries) {
      final der = _decodePem(await rootBundle.load(entry.key));
      expect(_fingerprint(der), entry.value, reason: entry.key);
    }
  });
}

List<int> _decodePem(ByteData data) {
  final text = utf8.decode(
    data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
  );
  final body = text
      .replaceAll('-----BEGIN CERTIFICATE-----', '')
      .replaceAll('-----END CERTIFICATE-----', '')
      .replaceAll(RegExp(r'\s'), '');
  return base64.decode(body);
}

String _fingerprint(List<int> der) {
  return sha256
      .convert(der)
      .bytes
      .map((byte) => byte.toRadixString(16).padLeft(2, '0').toUpperCase())
      .join(':');
}
