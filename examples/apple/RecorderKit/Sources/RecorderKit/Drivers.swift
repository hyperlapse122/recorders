/// The drivers of all recorders that this application supports. Nothing else in
/// the application names one.
///
/// Replace the PIN with the credentials of your user, from your own server or
/// the Keychain. Never put them into the source code.
public func drivers() -> [RecordersDriver] {
  [recordersToyDriver(pin: "1234")]
}
