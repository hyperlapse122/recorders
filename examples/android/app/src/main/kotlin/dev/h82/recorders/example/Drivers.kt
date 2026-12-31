package dev.h82.recorders.example

import uniffi.recorders_core.Driver
import uniffi.recorders_genspark.GensparkCredentials
import uniffi.recorders_genspark.gensparkDriver
import uniffi.recorders_plaud.plaudDriver
import uniffi.recorders_plaud.plaudRestoreAccount
import uniffi.toy_driver.toyDriver

/**
 * The drivers of all recorders that this application supports. Nothing else in
 * the application names one.
 *
 * The toy driver needs no credentials. A real application returns [driversOf].
 */
fun drivers(): List<Driver> = listOf(toyDriver(pin = "1234"))

/**
 * The real recorders, with the credentials of your user. Get them from the user
 * or your own server, and encrypt them with an Android Keystore key. Never put
 * them into the source code.
 *
 * [plaudAccount] is what `PlaudAccount.save` returned after `plaudSignIn`.
 */
fun driversOf(plaudAccount: ByteArray, genspark: GensparkCredentials): List<Driver> =
    listOf(plaudDriver(plaudRestoreAccount(plaudAccount)), gensparkDriver(genspark))
