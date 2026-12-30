package dev.h82.recorders.example

import uniffi.recorders_core.Driver
import uniffi.toy_driver.toyDriver

/**
 * The drivers of all recorders that this application supports. Nothing else in
 * the application names one.
 *
 * Replace the PIN with the credentials of your user, from your own server or
 * the Android Keystore. Never put them into the source code.
 */
fun drivers(): List<Driver> = listOf(toyDriver(pin = "1234"))
