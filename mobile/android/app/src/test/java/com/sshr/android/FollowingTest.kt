package com.sshr.android

import com.sshr.android.session.Following
import com.sshr.android.session.ListPosition
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FollowingTest {
    private val following = Following()

    private fun at(entry: Long, offset: Int = 0, moving: Boolean = false, atEnd: Boolean = false) =
        following.onPosition(ListPosition(moving, atEnd, entry, offset))

    @Test
    fun `goes to the end for new entries`() {
        assertTrue(at(0))
        assertFalse(at(5, atEnd = true))
        assertTrue(at(5))
    }

    @Test
    fun `stays where the user has scrolled up`() {
        at(5, atEnd = true)
        assertFalse(at(5, moving = true, atEnd = true))
        assertFalse(at(4, offset = 30, moving = true))
        assertFalse(at(4, offset = 30))
        assertFalse("something was added", at(4, offset = 30))
        assertFalse(at(5, moving = true, atEnd = true))
        assertFalse(at(5, atEnd = true))
        assertTrue("back at the end", at(5))
    }

    @Test
    fun `entries added under the finger do not end it`() {
        at(5, offset = 10, atEnd = true)
        at(5, offset = 10, moving = true, atEnd = true)
        assertFalse("not while the user scrolls", at(5, offset = 10, moving = true))
        assertTrue("made up for afterwards", at(5, offset = 10))
    }

    @Test
    fun `a movement that ends at once counts too`() {
        at(5, offset = 10, moving = true, atEnd = true)
        assertFalse(at(5, offset = 4))
    }
}
