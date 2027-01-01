package com.sshr.android

import com.sshr.android.data.AuthKind
import com.sshr.android.data.Drafts
import com.sshr.android.data.Host
import com.sshr.android.data.HostStore
import com.sshr.android.data.Secrets
import com.sshr.android.ui.HostForm
import com.sshr.android.ui.age
import com.sshr.android.ui.joinPath
import com.sshr.android.ui.parentDirectory
import com.sshr.android.ui.shorten
import com.sshr.core.KeyPair
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class DataTest {
    private val store = MemoryKeyValue()
    private val saved = mutableListOf<String>()
    private var keys = 0

    private fun form(hosts: HostStore, initial: Host?) = HostForm(
        initial, hosts, { _, kind, secret -> saved += "$kind $secret" }, hasPassword = false,
        generateKey = { KeyPair("private${++keys}", "public$keys") },
    )

    @Test
    fun `hosts are kept`() {
        val hosts = HostStore(store)
        val host = Host("1", "公司", "10.0.0.1", 2222, "me", AuthKind.PASSWORD, null, null)
        hosts.save(host)
        hosts.save(Host("2", "", "mac.example", 22, "me", AuthKind.KEY, "ssh-ed25519 AAAA", "SHA256:x"))
        hosts.setFingerprint("1", "SHA256:y")
        assertEquals(hosts.hosts, HostStore(store).hosts)
        assertEquals("SHA256:y", HostStore(store).find("1")?.fingerprint)
        hosts.remove("1")
        assertEquals(listOf("mac.example"), HostStore(store).hosts.map { it.title })
    }

    @Test
    fun `a new host gets a key that is saved once`() {
        val hosts = HostStore(store)
        val form = form(hosts, null)
        assertNotNull(form.problem)
        form.address = " mac.example "
        form.user = "me"
        assertNull(form.problem)
        form.save()
        form.save()
        assertEquals(1, hosts.hosts.size)
        assertEquals("mac.example", hosts.hosts[0].address)
        assertEquals("public1", hosts.hosts[0].publicKey)
        assertEquals(listOf("PRIVATE_KEY private1"), saved)
        for (port in listOf("", "0", "65536", "x")) {
            form.port = port
            assertNotNull(form.problem)
        }
    }

    @Test
    fun `another address is another host key`() {
        val hosts = HostStore(store)
        hosts.save(Host("1", "", "a", 22, "me", AuthKind.KEY, "public", "SHA256:x"))
        val form = form(hosts, hosts.find("1"))
        assertEquals("SHA256:x", form.fingerprint)
        assertEquals("public", form.publicKey)
        form.address = "b"
        form.save()
        assertNull(hosts.find("1")?.fingerprint)
        assertEquals(emptyList<String>(), saved)
    }

    @Test
    fun `a password is required once`() {
        val form = form(HostStore(store), null)
        form.address = "a"
        form.user = "me"
        form.auth = AuthKind.PASSWORD
        assertNotNull(form.problem)
        form.password = "secret"
        form.save()
        assertEquals("${Secrets.Kind.PASSWORD} secret", saved.last())
    }

    @Test
    fun `drafts belong to a session of a host`() {
        val drafts = Drafts(store, "h")
        val other = Drafts(store, "other")
        drafts.set(1u, "a")
        drafts.set(12u, "b")
        other.set(1u, "c")
        drafts.addWaiting(1u, "x")
        drafts.addWaiting(1u, "y")
        assertEquals(setOf(1uL), drafts.recoverWaiting())
        assertEquals("x\ny\na", drafts.get(1u))
        assertEquals(emptySet<ULong>(), drafts.recoverWaiting())
        drafts.keepOnly(setOf(1u))
        assertEquals("" to "x\ny\na", drafts.get(12u) to drafts.get(1u))
        drafts.removeAll()
        assertEquals("" to "c", drafts.get(1u) to other.get(1u))
    }

    @Test
    fun `paths and ages`() {
        assertEquals("~/demo", shorten("/Users/me/demo", "/Users/me"))
        assertEquals("~", shorten("/Users/me", "/Users/me"))
        assertEquals("/Users/mellow", shorten("/Users/mellow", "/Users/me"))
        assertEquals("/tmp", shorten("/tmp", ""))
        assertEquals("/Users", parentDirectory("/Users/me"))
        assertEquals("/", parentDirectory("/Users/"))
        assertNull(parentDirectory("/"))
        assertEquals("/tmp", joinPath("/", "tmp"))
        assertEquals("/a/b", joinPath("/a", "b"))
        assertEquals(listOf("刚刚", "2 分钟前", "2 小时前", "2 天前"), listOf(5L, 125, 7200, 200_000).map(::age))
    }
}
