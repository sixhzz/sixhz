package app.sixhz;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;

/**
 * Requests with methods that HttpURLConnection refuses, such as the PROPFIND of WebDAV. One
 * connection for each; the certificate is checked as always.
 */
final class Plain {
    private Plain() {}

    /** The same answer as Http.send(). */
    static byte[] send(String method, URL url, String[] headers, byte[] body, int seconds,
                       int largest) throws IOException {
        boolean safe = url.getProtocol().equals("https");
        int port = url.getPort() > 0 ? url.getPort() : url.getDefaultPort();
        try (Socket plain = new Socket()) {
            plain.connect(new InetSocketAddress(url.getHost(), port), 10_000);
            plain.setSoTimeout(seconds * 1000);
            try (Socket socket = safe ? secure(plain, url.getHost(), port) : plain) {
                OutputStream out = socket.getOutputStream();
                out.write(head(method, url, headers, body).getBytes(StandardCharsets.UTF_8));
                if (body != null) {
                    out.write(body);
                }
                out.flush();
                return read(new BufferedInputStream(socket.getInputStream()), largest);
            }
        }
    }

    private static Socket secure(Socket plain, String host, int port) throws IOException {
        SSLSocketFactory factory = (SSLSocketFactory) SSLSocketFactory.getDefault();
        SSLSocket socket = (SSLSocket) factory.createSocket(plain, host, port, true);
        SSLParameters checks = socket.getSSLParameters();
        checks.setEndpointIdentificationAlgorithm("HTTPS");
        socket.setSSLParameters(checks);
        socket.startHandshake();
        return socket;
    }

    private static String head(String method, URL url, String[] headers, byte[] body) {
        String path = url.getFile().isEmpty() ? "/" : url.getFile();
        String host = url.getHost() + (url.getPort() > 0 ? ":" + url.getPort() : "");
        StringBuilder head = new StringBuilder();
        head.append(method).append(' ').append(path).append(" HTTP/1.1\r\nHost: ").append(host);
        head.append("\r\nConnection: close\r\nContent-Length: ");
        head.append(body == null ? 0 : body.length);
        for (int i = 0; i + 1 < headers.length; i += 2) {
            head.append("\r\n").append(headers[i]).append(": ");
            head.append(headers[i + 1].replaceAll("[\r\n]", ""));
        }
        return head.append("\r\n\r\n").toString();
    }

    private static String line(InputStream in) throws IOException {
        ByteArrayOutputStream line = new ByteArrayOutputStream();
        int b;
        while ((b = in.read()) != '\n') {
            if (b < 0 || line.size() > 65536) {
                throw new IOException("the answer is cut");
            }
            line.write(b);
        }
        return new String(line.toByteArray(), StandardCharsets.UTF_8).trim();
    }

    private static byte[] read(InputStream in, int largest) throws IOException {
        int status;
        boolean chunked;
        long length;
        do {
            String[] first = line(in).split(" ", 3);
            status = Integer.parseInt(first[1]);
            chunked = false;
            length = -1;
            String header;
            while (!(header = line(in)).isEmpty()) {
                String low = header.toLowerCase(Locale.ROOT);
                if (low.startsWith("content-length:")) {
                    length = Long.parseLong(low.substring(15).trim());
                } else if (low.startsWith("transfer-encoding:")) {
                    chunked = low.contains("chunked");
                }
            }
            // "Go on" comes before the real answer.
        } while (status < 200);
        ByteArrayOutputStream answer = new ByteArrayOutputStream();
        for (int shift = 24; shift >= 0; shift -= 8) {
            answer.write(status >> shift);
        }
        if (chunked) {
            long size;
            while ((size = Long.parseLong(line(in).split(";")[0].trim(), 16)) > 0) {
                copy(in, answer, size, largest);
                line(in);
            }
        } else {
            copy(in, answer, length, largest);
        }
        return answer.toByteArray();
    }

    /** `length` bytes, or all there is when it is negative. */
    private static void copy(InputStream in, ByteArrayOutputStream out, long length, int largest)
            throws IOException {
        byte[] part = new byte[16384];
        long left = length < 0 ? Long.MAX_VALUE : length;
        while (left > 0) {
            int n = in.read(part, 0, (int) Math.min(part.length, left));
            if (n < 0 && length < 0) {
                return;
            }
            if (n < 0 || out.size() + n > largest) {
                throw new IOException("the answer is cut or too long");
            }
            out.write(part, 0, n);
            left -= n;
        }
    }
}