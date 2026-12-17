package app.sixhz;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.Arrays;
import java.util.List;

/**
 * Requests to the internet for Rust, over the TLS and the certificates of Android. Called on
 * threads of Rust, never on the main one.
 */
final class Http {
    private static final int LARGEST = 64 << 20;
    private static final List<String> KNOWN = Arrays.asList("GET", "POST", "HEAD", "PUT", "DELETE");

    private Http() {}

    /**
     * Sends `body`, unless it is null, and gives the status in four bytes, then the answer. Null
     * when there was none. `headers` are names and values, one after the other.
     */
    static byte[] send(String method, String address, String[] headers, byte[] body, int seconds) {
        HttpURLConnection http = null;
        try {
            URL url = new URL(address);
            if (!KNOWN.contains(method)) {
                return Plain.send(method, url, headers, body, seconds, LARGEST);
            }
            http = (HttpURLConnection) url.openConnection();
            http.setRequestMethod(method);
            http.setConnectTimeout(10_000);
            http.setReadTimeout(seconds * 1000);
            for (int i = 0; i + 1 < headers.length; i += 2) {
                http.setRequestProperty(headers[i], headers[i + 1]);
            }
            if (body != null) {
                http.setDoOutput(true);
                http.setFixedLengthStreamingMode(body.length);
                try (OutputStream out = http.getOutputStream()) {
                    out.write(body);
                }
            }
            int status = http.getResponseCode();
            ByteArrayOutputStream answer = new ByteArrayOutputStream();
            for (int shift = 24; shift >= 0; shift -= 8) {
                answer.write(status >> shift);
            }
            try (InputStream in = status < 400 ? http.getInputStream() : http.getErrorStream()) {
                if (in != null) {
                    byte[] all = all(in, LARGEST);
                    answer.write(all, 0, all.length);
                }
            }
            // Not disconnected: a file of a server comes in many requests over one connection.
            return answer.toByteArray();
        } catch (IOException | RuntimeException unreachable) {
            if (http != null) {
                http.disconnect();
            }
            return null;
        }
    }

    static byte[] all(InputStream in, int most) throws IOException {
        ByteArrayOutputStream all = new ByteArrayOutputStream();
        byte[] part = new byte[16384];
        int n;
        while (all.size() < most && (n = in.read(part)) > 0) {
            all.write(part, 0, n);
        }
        return all.toByteArray();
    }
}