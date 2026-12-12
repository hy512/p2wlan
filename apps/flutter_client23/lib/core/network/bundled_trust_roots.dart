import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// Root certificates that older Android releases do not ship.
///
/// `dart:io` does not use Android's `TrustManager` or the app's
/// `network_security_config.xml`: its BoringSSL reads the system CA directory
/// (`/system/etc/security/cacerts`) directly. Android only added
/// `ISRG Root X1` in 7.1.1 (API 25), so Android 6.0 and 7.0 reject every
/// Let's Encrypt certificate, including the ones used by self-hosted control
/// servers.
///
/// These PEM files are appended to the default context so those devices can
/// validate Let's Encrypt chains. Hostname verification and certificate
/// validity checks stay enabled; this only adds trust anchors, it never
/// bypasses verification.
const bundledTrustRootAssets = <String>[
  'assets/certs/isrg-root-x1.pem',
  'assets/certs/isrg-root-x2.pem',
];

bool _installed = false;

/// Appends [bundledTrustRootAssets] to [context].
///
/// Split out from [installBundledTrustRoots] so tests can load the bundle into
/// a throw-away context without touching the process-wide default.
Future<void> addBundledTrustRoots(
  SecurityContext context, {
  AssetBundle? bundle,
}) async {
  final source = bundle ?? rootBundle;
  for (final asset in bundledTrustRootAssets) {
    final data = await source.load(asset);
    context.setTrustedCertificatesBytes(
      data.buffer.asUint8List(data.offsetInBytes, data.lengthInBytes),
    );
  }
}

/// Installs the bundled roots into `SecurityContext.defaultContext` once.
///
/// `SecurityContext.defaultContext` is per isolate, so an isolate that creates
/// its own `HttpClient` has to call this again. Every HTTP client in this app
/// is created from the root isolate, which is why startup is enough today.
///
/// A failure is logged and swallowed: without the extra roots the app behaves
/// exactly as it did before, and the TLS error stays diagnosable instead of
/// turning into a startup crash.
Future<void> installBundledTrustRoots() async {
  if (!Platform.isAndroid || _installed) return;
  try {
    await addBundledTrustRoots(SecurityContext.defaultContext);
    _installed = true;
  } catch (error) {
    debugPrint('p2wlan: failed to install bundled trust roots: $error');
  }
}
