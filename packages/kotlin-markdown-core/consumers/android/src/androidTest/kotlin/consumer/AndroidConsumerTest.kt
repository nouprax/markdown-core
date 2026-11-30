package consumer

import androidx.test.ext.junit.runners.AndroidJUnit4
import com.nouprax.markdown.core.Document
import com.nouprax.markdown.core.Edit
import com.nouprax.markdown.core.Heading
import com.nouprax.markdown.core.Session
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class AndroidConsumerTest {
    @Test
    fun aarSelectsAndLoadsTheDeviceNativeLibrary() {
        val heading = Document.parse("# Android\n").content.single() as Heading
        assertEquals(1, heading.level)
        Session.open("# Android\n").use { session ->
            val diff = session.applyEdits(listOf(Edit.replace(0L, 1L, "##")))
            assertEquals(2L, diff.newRevision)
            assertEquals(2, (session.document().content.single() as Heading).level)
        }
    }
}
