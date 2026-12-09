package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

@RunWith(AndroidJUnit4::class)
class HostDirectoryTest {
    @Test fun prefixSelection() {
        fun ip(host: String) = InetAddress.getByName(host).address
        assertTrue(HostDiscovery.onSameNetwork(ip("192.168.50.107"), ip("192.168.50.4"), 24))
        assertFalse(HostDiscovery.onSameNetwork(ip("192.168.50.107"), ip("192.168.1.99"), 24))
        assertTrue(HostDiscovery.onSameNetwork(ip("10.42.1.9"), ip("10.42.2.11"), 22))
        assertFalse(HostDiscovery.onSameNetwork(ip("10.42.1.9"), ip("10.42.8.11"), 22))
        assertFalse(HostDiscovery.onSameNetwork(ip("::1"), ip("127.0.0.1"), 16))
    }

    @Test fun discoverIsolatedLanHost() {
        val expected = InstrumentationRegistry.getArguments().getString("expectDiscovery")
        assumeTrue("Pass the name of the isolated LAN advertisement", !expected.isNullOrBlank())
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val discovery = HostDiscovery(instrumentation.targetContext)
        val finished = CountDownLatch(1)
        val hosts = AtomicReference<List<LanHost>>(emptyList())
        val failure = AtomicReference<String?>()
        try {
            instrumentation.runOnMainSync {
                discovery.scan { list, problem, scanning ->
                    hosts.set(list)
                    failure.set(problem)
                    if (!scanning) finished.countDown()
                }
            }
            assertTrue("Discovery did not finish", finished.await(8, TimeUnit.SECONDS))
            assertEquals(failure.get(), expected, hosts.get().firstOrNull { it.label == expected }?.label)
        } finally {
            instrumentation.runOnMainSync { discovery.stop() }
        }
    }
}
