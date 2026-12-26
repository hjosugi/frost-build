import java.io.*;
import java.nio.charset.StandardCharsets;
import javax.tools.ToolProvider;

// Single-request-at-a-time bridge. Only the JVM and JDK classes stay warm.
// JavaCompiler.run creates a new javac context and file manager on each call.
class FrostJavac {
    public static void main(String[] args) throws IOException {
        DataInputStream in = new DataInputStream(new BufferedInputStream(System.in));
        DataOutputStream out = new DataOutputStream(new BufferedOutputStream(System.out));
        System.setOut(System.err);
        for (;;) {
            int count;
            try {
                count = in.readInt();
            } catch (EOFException done) {
                return;
            }
            String[] argv = new String[count];
            for (int i = 0; i < count; i++) {
                int len = in.readInt();
                byte[] bytes = new byte[len];
                in.readFully(bytes);
                argv[i] = new String(bytes, StandardCharsets.UTF_8);
            }
            ByteArrayOutputStream diagnostics = new ByteArrayOutputStream();
            int status = ToolProvider.getSystemJavaCompiler().run(
                InputStream.nullInputStream(), diagnostics, diagnostics, argv);
            out.writeInt(status);
            out.writeInt(diagnostics.size());
            diagnostics.writeTo(out);
            out.flush();
        }
    }
}
