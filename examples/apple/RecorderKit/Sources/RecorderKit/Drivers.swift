import Foundation

/// The drivers of all recorders that this application supports. Nothing else in
/// the application names one.
///
/// The toy driver needs no credentials. A real application returns
/// `drivers(plaudAccount:genspark:)`.
public func drivers() -> [RecordersDriver] {
  [recordersToyDriver(pin: "1234")]
}

/// The real recorders, with the credentials of your user. Get them from the user
/// or your own server, and keep them in the Keychain. Never put them into the
/// source code.
///
/// `plaudAccount` is what `RecordersPlaudAccount.save` returned after
/// `recordersPlaudSignIn`.
public func drivers(
  plaudAccount: Data, genspark: RecordersGensparkCredentials
) throws -> [RecordersDriver] {
  [
    recordersPlaudDriver(account: try recordersPlaudRestoreAccount(saved: plaudAccount)),
    try recordersGensparkDriver(credentials: genspark),
  ]
}
