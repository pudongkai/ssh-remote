// Added for SSHRemote.
package com.termux.view;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

public class VerticalScrollTest {

    private final VerticalScroll scroll = new VerticalScroll();

    @Test
    public void followsTheCursorOnATallScreen() {
        assertEquals(30, scroll.update(20, 50, 0, 49).top());
        assertEquals(0, scroll.update(20, 50, 0, 5).top());
        assertEquals(0, scroll.update(20, 20, 100, 19).top());
    }

    @Test
    public void reachesTheFirstRowWithoutHistory() {
        scroll.update(20, 50, 0, 49).scrollBy(-100);
        assertEquals(0, scroll.top());
        scroll.scrollBy(100);
        assertEquals(30, scroll.top());
    }

    @Test
    public void staysInRangeWhenTheViewGrows() {
        scroll.update(15, 50, 3, 49).scrollBy(-100);
        assertEquals(-3, scroll.top());
        assertEquals(-3, scroll.update(40, 50, 3, 49).top());
        assertEquals(0, scroll.update(40, 50, 0, 49).top());
    }

    @Test
    public void staysOnTheSameLinesWhileScrolledUp() {
        scroll.update(20, 50, 10, 49).scrollBy(-10);
        assertEquals(20, scroll.top());
        assertEquals(20, scroll.update(20, 50, 10, 3).top());
        assertTrue(scroll.update(20, 50, 12, 49).onLinesAdded(2, false));
        assertEquals(18, scroll.top());
    }

    @Test
    public void holdsStillWhileSelecting() {
        scroll.update(20, 50, 0, 49);
        assertTrue(scroll.onLinesAdded(0, true));
        assertEquals(30, scroll.update(20, 50, 0, 3).top());
        assertTrue(scroll.update(20, 50, 5, 3).onLinesAdded(5, true));
        assertEquals(25, scroll.top());
        assertFalse(scroll.onLinesAdded(100, true));
        assertEquals(0, scroll.top());
    }

    @Test
    public void selectionScrollsToTheLastRow() {
        scroll.update(20, 50, 5, 25).hold(100);
        assertEquals(30, scroll.top());
        scroll.hold(-100);
        assertEquals(-5, scroll.top());
        scroll.onLinesAdded(0, false);
        assertEquals(6, scroll.top());
    }
}
