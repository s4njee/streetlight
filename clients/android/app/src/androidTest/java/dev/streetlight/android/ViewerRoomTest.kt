package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class ViewerRoomTest {
    @Test fun aRoomReadsAsTheHostSendsIt() {
        val room = ViewerRoom.parse("""{"viewers":[{"id":1,"name":"Desk","control":true,"you":false},
            {"id":4,"name":"Tablet","control":false,"you":true}],"asking":[],"waiting":true}""")
        assertFalse(room.inControl)
        assertEquals("Desk", room.controller?.name)
        assertTrue(room.waiting)
        val asked = ViewerRoom.parse("""{"viewers":[{"id":4,"name":"Tablet","control":true,"you":true}],
            "asking":[{"id":7,"name":"Phone","control":true}],"waiting":false}""")
        assertTrue(asked.inControl)
        assertEquals(listOf(ViewerRoom.Ask(7, "Phone", true)), asked.asking)
    }

    @Test fun aRoomSaysWhoPlays() {
        val room = ViewerRoom.parse("""{"viewers":[{"id":1,"name":"Desk","control":true,"you":true,"playing":false,"asks_to_play":false},
            {"id":4,"name":"Tablet","control":false,"you":false,"playing":false,"asks_to_play":true}],"asking":[],"waiting":false,
            "play":{"you":false,"waiting":false,"allowed":true}}""")
        assertEquals(listOf(4L), room.askingToPlay.map { it.id })
        assertFalse(room.playsAlong)
        assertEquals(ViewerRoom.Play(you = false, waiting = false, allowed = true), room.play)
    }
}
