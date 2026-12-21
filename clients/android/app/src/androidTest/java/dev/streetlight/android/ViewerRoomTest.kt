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
}
