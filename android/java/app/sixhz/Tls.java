package app.sixhz;

import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.security.GeneralSecurityException;
import java.security.cert.X509Certificate;
import java.util.Arrays;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

/**
 * Connections over TLS for Rust, to speakers on the local network only. A Cast speaker shows a
 * certificate of its own making, which every sender accepts: nothing secret goes over these.
 */
final class Tls {
    private static final Map<Integer, Tls> OPEN = new ConcurrentHashMap<>();
    private static final AtomicInteger LAST = new AtomicInteger();
    private static final byte[] END = new byte[0];

    private final SSLSocket socket;
    /** What the speaker said, read on a thread of its own, so that a wait never breaks a record. */
    private final BlockingQueue<byte[]> said = new LinkedBlockingQueue<>(256);

    private Tls(SSLSocket socket) {
        this.socket = socket;
    }

    private static final class Anyone implements X509TrustManager {
        @Override
        public void checkClientTrusted(X509Certificate[] chain, String type) {}

        @Override
        public void checkServerTrusted(X509Certificate[] chain, String type) {}

        @Override
        public X509Certificate[] getAcceptedIssuers() {
            return new X509Certificate[0];
        }
    }

    /** The number of the connection and the address of the phone in it; empty when it failed. */
    static String open(String host, int port) {
        Socket plain = new Socket();
        try {
            plain.connect(new InetSocketAddress(host, port), 5000);
            if (!plain.getInetAddress().isSiteLocalAddress()
                && !plain.getInetAddress().isLinkLocalAddress()) {
                plain.close();
                return "";
            }
            plain.setTcpNoDelay(true);
            SSLContext context = SSLContext.getInstance("TLS");
            context.init(null, new TrustManager[] {new Anyone()}, null);
            SSLSocket socket = (SSLSocket) context.getSocketFactory()
                .createSocket(plain, host, port, true);
            socket.setSoTimeout(5000);
            socket.startHandshake();
            socket.setSoTimeout(0);
            Tls tls = new Tls(socket);
            int id = LAST.incrementAndGet();
            OPEN.put(id, tls);
            Thread reader = new Thread(tls::read, "cast reader");
            reader.setDaemon(true);
            reader.start();
            return id + " " + plain.getLocalAddress().getHostAddress();
        } catch (IOException | GeneralSecurityException | RuntimeException failed) {
            try {
                plain.close();
            } catch (IOException closed) {
                // It was not open.
            }
            return "";
        }
    }

    private void read() {
        byte[] part = new byte[8192];
        try (InputStream in = socket.getInputStream()) {
            int n;
            while ((n = in.read(part)) >= 0) {
                said.put(Arrays.copyOf(part, n));
            }
        } catch (IOException | InterruptedException | RuntimeException gone) {
            // Told below.
        }
        said.offer(END);
    }

    /** A 1 and what the speaker said, or nothing yet; a single 0 once the connection ended. */
    static byte[] read(int id) {
        Tls tls = OPEN.get(id);
        byte[] next = null;
        try {
            next = tls == null ? END : tls.said.poll(100, TimeUnit.MILLISECONDS);
        } catch (InterruptedException stopped) {
            Thread.currentThread().interrupt();
        }
        if (next == END) {
            return new byte[] {0};
        }
        byte[] all = new byte[next == null ? 1 : next.length + 1];
        all[0] = 1;
        if (next != null) {
            System.arraycopy(next, 0, all, 1, next.length);
        }
        return all;
    }

    static boolean write(int id, byte[] bytes) {
        Tls tls = OPEN.get(id);
        if (tls == null) {
            return false;
        }
        try {
            OutputStream out = tls.socket.getOutputStream();
            out.write(bytes);
            out.flush();
            return true;
        } catch (IOException | RuntimeException gone) {
            return false;
        }
    }

    static void close(int id) {
        Tls tls = OPEN.remove(id);
        if (tls != null) {
            try {
                tls.socket.close();
            } catch (IOException | RuntimeException gone) {
                // It was closed by the speaker.
            }
        }
    }
}