package dev.h82.recorders.example.platform

import android.Manifest
import android.net.ConnectivityManager.NetworkCallback
import android.net.Network
import android.net.NetworkRequest
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.mockito.ArgumentCaptor
import org.mockito.ArgumentMatchers.any
import org.mockito.Mockito.doReturn
import org.mockito.Mockito.mock
import org.mockito.Mockito.never
import org.mockito.Mockito.verify
import org.mockito.Mockito.`when`
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import uniffi.recorders_core.PlatformException

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
@OptIn(ExperimentalCoroutinesApi::class)
class AndroidHotspotTest {
    private val phone = FakePhone()
    private val hotspot = AndroidHotspot(phone.context)
    private val network = mock(Network::class.java)
    private var bound: Network? = null

    @Before
    fun bindTheProcess() {
        `when`(phone.connectivity.boundNetworkForProcess).thenAnswer { bound }
        `when`(phone.connectivity.bindProcessToNetwork(any())).thenAnswer {
            bound = it.getArgument(0)
            true
        }
    }

    @Test
    fun asksOnlyAfterTheRecorderHadTimeToTurnItsNetworkOn() = runTest {
        val joining = launch { join() }
        advanceTimeBy(NETWORK_START_MS)
        verify(phone.connectivity, never()).requestNetwork(any(), any<NetworkCallback>())
        val callback = requested()
        assertFalse(joining.isCompleted)
        callback.onAvailable(network)
        joining.join()
        assertEquals(network, bound)

        hotspot.leave()
        assertNull(bound)
        verify(phone.connectivity).unregisterNetworkCallback(callback)
        hotspot.leave()
    }

    @Test
    fun cancellingEarlyNeverAsksTheUser() = runTest {
        val joining = launch { join() }
        advanceTimeBy(1_500)
        joining.cancelAndJoin()
        advanceTimeBy(10_000)
        verify(phone.connectivity, never()).requestNetwork(any(), any<NetworkCallback>())
        hotspot.leave()
    }

    @Test
    fun cancellingWithdrawsTheRequestAndIgnoresALateNetwork() = runTest {
        val joining = launch { join() }
        val callback = requested()
        joining.cancelAndJoin()
        verify(phone.connectivity).unregisterNetworkCallback(callback)
        callback.onAvailable(network)
        assertNull(bound)
    }

    @Test
    fun aDeclinedRequestFailsAndLeavesNothingBehind() = runTest {
        val joining = async { failure<PlatformException.Failed> { join() } }
        val callback = requested()
        callback.onUnavailable()
        joining.await()
        verify(phone.connectivity).unregisterNetworkCallback(callback)
        assertNull(bound)
    }

    @Test
    fun aLostNetworkFreesTheProcessAtOnce() = runTest {
        val joining = launch { join() }
        val callback = requested()
        callback.onAvailable(network)
        joining.join()
        callback.onLost(network)
        assertNull(bound)
        hotspot.leave()
    }

    @Test
    fun reportsThatThePreviousNetworkWasNotRestored() = runTest {
        val previous = mock(Network::class.java)
        bound = previous
        val joining = launch { join() }
        requested().onAvailable(network)
        joining.join()
        doReturn(false).`when`(phone.connectivity).bindProcessToNetwork(previous)
        failure<PlatformException.Failed> { hotspot.leave() }
        assertNull(bound)
    }

    @Test
    fun aSecondJoinDoesNotDisturbTheFirst() = runTest {
        val joining = launch { join() }
        val callback = requested()
        failure<PlatformException.Failed> { join() }
        callback.onAvailable(network)
        joining.join()
        assertEquals(network, bound)
    }

    @Test
    fun doesNotJoinWithoutPermission() = runTest {
        phone.deny(Manifest.permission.NEARBY_WIFI_DEVICES)
        failure<PlatformException.PermissionDenied> { join() }
    }

    private suspend fun join() = hotspot.join("RECORDER", "password")

    private fun TestScope.requested(): NetworkCallback {
        advanceTimeBy(NETWORK_START_MS)
        runCurrent()
        val callbacks = ArgumentCaptor.forClass(NetworkCallback::class.java)
        verify(phone.connectivity).requestNetwork(any<NetworkRequest>(), callbacks.capture())
        return callbacks.value
    }
}
