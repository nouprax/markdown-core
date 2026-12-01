package consumer;

import com.nouprax.markdown.core.Document;
import com.nouprax.markdown.core.Edit;
import com.nouprax.markdown.core.EditDiff;
import com.nouprax.markdown.core.MarkupDumper;
import com.nouprax.markdown.core.Session;
import java.util.List;

public final class Main {
    private Main() {}

    public static void main(String[] args) {
        // A Java caller reaches the one parse entry through the companion: the
        // dialect has no switches, so there is nothing else to pass.
        String source = "héllo 🚀\n";
        Document document = Document.Companion.parse(source);
        if (document.getContent().size() != 1) {
            throw new IllegalStateException("Document.parse returned unexpected top-level content");
        }
        String dump = MarkupDumper.INSTANCE.dump(document, source);
        if (!dump.contains("héllo 🚀")) {
            throw new IllegalStateException("JNI payload returned an unexpected document: " + dump);
        }
        try (Session session = Session.open(source)) {
            EditDiff diff = session.applyEdits(List.of(Edit.replace(6L, 8L, "world")));
            if (diff.getNewRevision() != 2L || !"héllo world\n".equals(session.text())) {
                throw new IllegalStateException("Session edit failed in Java Maven consumer");
            }
        }
    }
}
