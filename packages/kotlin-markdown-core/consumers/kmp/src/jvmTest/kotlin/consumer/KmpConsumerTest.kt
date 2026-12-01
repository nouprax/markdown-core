package consumer

import com.nouprax.markdown.core.Document
import com.nouprax.markdown.core.Edit
import com.nouprax.markdown.core.MarkupDumper
import com.nouprax.markdown.core.Session
import kotlin.test.Test
import kotlin.test.assertEquals

class KmpConsumerTest {
    @Test
    fun rootMetadataSelectsTheJvmVariant() {
        val source = "# KMP consumer\n"
        val document = Document.parse(source)
        assertEquals(1, document.content.size)
        assertEquals(document.dump(source), MarkupDumper.dump(document, source))
        Session.open(source).use { session ->
            session.applyEdits(listOf(Edit.replace(2L, 5L, "Incremental")))
            assertEquals(Document.parse("# Incremental consumer\n"), session.document())
        }
    }
}
