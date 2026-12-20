package com.hipago.app;

import android.content.Context;
import android.os.Build;

import com.getcapacitor.JSObject;
import com.getcapacitor.Plugin;
import com.getcapacitor.PluginCall;
import com.getcapacitor.PluginMethod;
import com.getcapacitor.annotation.CapacitorPlugin;

import org.json.JSONArray;

import java.io.File;
import java.io.IOException;
import java.math.BigInteger;
import java.net.URI;
import java.net.URISyntaxException;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Collections;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import uniffi.bypass.BypassKt;
import uniffi.bypass.BypassResponse;

/**
 * Capacitor plugin for ISP bypass on Android.
 * Wraps the Rust bypass-core library via UniFFI Kotlin bindings.
 */
@CapacitorPlugin(name = "Bypass")
public class BypassPlugin extends Plugin {
    private static final int MAX_HEADER_COUNT = 16;
    private static final int MAX_HEADER_NAME_LENGTH = 64;
    private static final int MAX_HEADER_VALUE_LENGTH = 4096;
    private static final int MAX_CACHE_KEY_LENGTH = 200;
    private static final int MAX_DNS_HOSTNAME_LENGTH = 253;
    private static final int MAX_DNS_LABEL_LENGTH = 63;
    private static final BigInteger MAX_UNSIGNED_LONG =
            new BigInteger("18446744073709551615");

    private static final Set<String> ALLOWED_HEADERS = Collections.unmodifiableSet(
            new LinkedHashSet<>(Arrays.asList(
                    "accept",
                    "accept-language",
                    "origin",
                    "range",
                    "referer",
                    "sec-fetch-dest",
                    "sec-fetch-mode",
                    "sec-fetch-site",
                    "user-agent"
            ))
    );

    private static final Pattern BYTE_RANGE =
            Pattern.compile("^bytes=([0-9]+)-([0-9]+)\\z");

    @PluginMethod
    public void fetch(PluginCall call) {
        String url = call.getString("url");
        final Map<String, String> headers;
        try {
            requireAllowedBypassUrl(url);
            headers = validateHeaders(parseHeaders(call));
        } catch (Exception e) {
            call.reject("Invalid bypass request: " + e.getMessage(), e);
            return;
        }

        // Call Rust bypass-core via UniFFI bindings on background thread
        final String finalUrl = url;

        new Thread(() -> {
            try {
                BypassResponse resp = BypassKt.bypassFetch(finalUrl, headers);

                JSObject result = new JSObject();
                result.put("status", resp.getStatus());

                // Convert headers
                JSObject respHeaders = new JSObject();
                for (Map.Entry<String, String> entry : resp.getHeaders().entrySet()) {
                    respHeaders.put(entry.getKey(), entry.getValue());
                }
                result.put("headers", respHeaders);

                // Convert body to JSON array of bytes
                JSONArray bodyArray = new JSONArray();
                for (byte b : resp.getBody()) {
                    bodyArray.put(b & 0xFF);
                }
                result.put("body", bodyArray);

                call.resolve(result);
            } catch (Exception e) {
                call.reject("Bypass fetch failed: " + e.getMessage(), e);
            }
        }).start();
    }

    /**
     * Stream a URL's body to one canonical child of the app image-cache directory
     * (one chunk at a time in native code — the image never enters the JS heap).
     * The JS adapter then serves the file via Capacitor.convertFileSrc.
     * Resolves { size } = total bytes written.
     */
    @PluginMethod
    public void downloadToFile(PluginCall call) {
        String url = call.getString("url");
        String path = call.getString("path");
        final Map<String, String> headers;
        final File destination;
        try {
            requireAllowedBypassUrl(url);
            headers = validateHeaders(parseHeaders(call));
            Context context = getContext();
            if (context == null || context.getCacheDir() == null) {
                throw new IllegalStateException("App cache directory is unavailable.");
            }
            destination = resolveImageCacheDestination(context.getCacheDir(), path);
        } catch (Exception e) {
            call.reject("Invalid bypass download request: " + e.getMessage(), e);
            return;
        }

        final String finalUrl = url;

        new Thread(() -> {
            try {
                long size = BypassKt.bypassDownloadToFile(
                        finalUrl,
                        headers,
                        destination.getAbsolutePath()
                );
                JSObject result = new JSObject();
                result.put("size", size);
                call.resolve(result);
            } catch (Exception e) {
                call.reject("Bypass download failed: " + e.getMessage(), e);
            }
        }).start();
    }

    private static Map<String, String> parseHeaders(PluginCall call) {
        JSObject data = call.getData();
        JSObject headersObj = call.getObject("headers", null);
        if (headersObj == null) {
            if (data != null && data.has("headers") && !data.isNull("headers")) {
                throw new IllegalArgumentException("Bypass request headers must be an object.");
            }
            return null;
        }
        Map<String, String> headers = new LinkedHashMap<>();
        Iterator<String> keys = headersObj.keys();
        while (keys.hasNext()) {
            String key = keys.next();
            Object raw = headersObj.opt(key);
            if (!(raw instanceof String)) {
                throw new IllegalArgumentException("Bypass request header value must be a string: " + key);
            }
            headers.put(key, (String) raw);
        }
        return headers;
    }

    static void requireAllowedBypassUrl(String rawUrl) {
        if (rawUrl == null || rawUrl.isEmpty()) {
            throw new IllegalArgumentException("Bypass URL is required.");
        }
        if (containsControlChar(rawUrl)) {
            throw new IllegalArgumentException("Bypass URL contains invalid characters.");
        }
        final URI uri;
        try {
            uri = new URI(rawUrl);
        } catch (URISyntaxException e) {
            throw new IllegalArgumentException("Invalid bypass URL.", e);
        }
        if (uri.isOpaque() || uri.getScheme() == null
                || !uri.getScheme().equalsIgnoreCase("https")) {
            throw new IllegalArgumentException("Bypass URL must use HTTPS.");
        }
        if (uri.getRawUserInfo() != null) {
            throw new IllegalArgumentException("Bypass URL must not contain user information.");
        }
        if (uri.getRawFragment() != null) {
            throw new IllegalArgumentException("Bypass URL must not contain a fragment.");
        }
        int port = uri.getPort();
        if (port != -1 && port != 443) {
            throw new IllegalArgumentException("Bypass URL must use HTTPS port 443.");
        }
        String host = uri.getHost();
        if (host == null || host.isEmpty()) {
            throw new IllegalArgumentException("Bypass URL must contain a host.");
        }
        String lowerHost = host.toLowerCase(Locale.ROOT);
        if (!isAllowedBypassHost(lowerHost)) {
            throw new IllegalArgumentException("Bypass URL host is not allowed: " + lowerHost);
        }
    }

    static Map<String, String> validateHeaders(Map<String, String> headers) {
        if (headers == null) {
            return null;
        }
        if (headers.size() > MAX_HEADER_COUNT) {
            throw new IllegalArgumentException("Too many bypass request headers.");
        }

        Map<String, String> normalized = new LinkedHashMap<>();
        for (Map.Entry<String, String> entry : headers.entrySet()) {
            String name = entry.getKey();
            String value = entry.getValue();
            if (name == null || value == null || name.isEmpty()) {
                throw new IllegalArgumentException("Bypass request header is invalid.");
            }
            String lowerName = name.toLowerCase(Locale.ROOT);
            if (!ALLOWED_HEADERS.contains(lowerName)) {
                throw new IllegalArgumentException(
                        "Bypass request header is not allowed: " + name
                );
            }
            if (normalized.containsKey(lowerName)) {
                throw new IllegalArgumentException(
                        "Duplicate bypass request header: " + name
                );
            }
            if (name.length() > MAX_HEADER_NAME_LENGTH
                    || value.length() > MAX_HEADER_VALUE_LENGTH
                    || containsControlChar(name)
                    || containsControlChar(value)) {
                throw new IllegalArgumentException(
                        "Bypass request header is invalid: " + name
                );
            }
            if (lowerName.equals("range") && !isValidByteRange(value)) {
                throw new IllegalArgumentException(
                        "Bypass Range header must match bytes=<start>-<end>."
                );
            }
            if (lowerName.equals("origin") && !value.equals("https://hitomi.la")) {
                throw new IllegalArgumentException(
                        "Bypass Origin header must be https://hitomi.la."
                );
            }
            if (lowerName.equals("referer") && !value.equals("https://hitomi.la/")) {
                throw new IllegalArgumentException(
                        "Bypass Referer header must be https://hitomi.la/."
                );
            }
            normalized.put(lowerName, value);
        }
        return normalized.isEmpty()
                ? null
                : Collections.unmodifiableMap(normalized);
    }

    static boolean isValidByteRange(String value) {
        if (value == null) {
            return false;
        }
        Matcher match = BYTE_RANGE.matcher(value);
        if (!match.matches()) {
            return false;
        }
        try {
            BigInteger start = new BigInteger(match.group(1));
            BigInteger end = new BigInteger(match.group(2));
            return start.compareTo(MAX_UNSIGNED_LONG) <= 0
                    && end.compareTo(MAX_UNSIGNED_LONG) <= 0
                    && start.compareTo(end) <= 0;
        } catch (NumberFormatException ignored) {
            return false;
        }
    }

    static void validateCacheKey(String cacheKey) {
        if (cacheKey == null || cacheKey.isEmpty()
                || cacheKey.length() > MAX_CACHE_KEY_LENGTH
                || cacheKey.equals(".") || cacheKey.equals("..")) {
            throw new IllegalArgumentException(
                    "Image cache key is empty, reserved, or too long."
            );
        }
        for (int i = 0; i < cacheKey.length(); i++) {
            char c = cacheKey.charAt(i);
            if (!isAsciiAlphaNum(c) && c != '.' && c != '_' && c != '-') {
                throw new IllegalArgumentException(
                        "Image cache key contains unsupported characters."
                );
            }
        }
    }

    static File resolveImageCacheDestination(File appCacheDir, String requestedPath)
            throws IOException {
        if (appCacheDir == null || requestedPath == null || requestedPath.isEmpty()) {
            throw new IllegalArgumentException("Image cache destination is required.");
        }
        for (int i = 0; i < requestedPath.length(); i++) {
            char c = requestedPath.charAt(i);
            if (c < 0x20 || c == 0x7f) {
                throw new IllegalArgumentException(
                        "Image cache destination contains invalid characters."
                );
            }
        }
        if (requestedPath.endsWith("/") || requestedPath.endsWith("\\")) {
            throw new IllegalArgumentException(
                    "Image cache destination must include a valid file name."
            );
        }
        for (String segment : requestedPath.split("[\\\\/]")) {
            if (segment.equals("..")) {
                throw new IllegalArgumentException(
                        "Image cache destination must not contain parent directory traversal."
                );
            }
        }

        File requested = new File(requestedPath);
        if (!requested.isAbsolute()) {
            throw new IllegalArgumentException(
                    "Image cache destination must be an absolute path."
            );
        }
        String fileName = requested.getName();
        validateCacheKey(fileName);
        File requestedParent = requested.getParentFile();
        if (requestedParent == null) {
            throw new IllegalArgumentException(
                    "Image cache destination has no parent directory."
            );
        }

        File canonicalAppCache = appCacheDir.getCanonicalFile();
        File rawImageCacheDir = new File(canonicalAppCache, "image-cache");
        if (isSymbolicLink(rawImageCacheDir)) {
            throw new SecurityException("Image cache directory must not be a symlink.");
        }
        File canonicalRoot = rawImageCacheDir.getCanonicalFile();
        if (!canonicalRoot.equals(rawImageCacheDir)) {
            throw new SecurityException("Image cache directory must not be a symlink.");
        }
        if (canonicalRoot.exists() && !canonicalRoot.isDirectory()) {
            throw new IOException("Image cache path is not a directory.");
        }

        File canonicalParent = requestedParent.getCanonicalFile();
        if (!canonicalParent.equals(canonicalRoot)) {
            throw new SecurityException(
                    "Image cache destination must stay inside the image-cache directory."
            );
        }

        File resolved = new File(canonicalRoot, fileName);
        if (isSymbolicLink(resolved)) {
            throw new SecurityException("Image cache destination must not be a symlink.");
        }
        File canonicalResolved = resolved.getCanonicalFile();
        if (!canonicalResolved.equals(resolved)) {
            throw new SecurityException("Image cache destination must not be a symlink.");
        }
        if (canonicalResolved.isDirectory()) {
            throw new IllegalArgumentException(
                    "Image cache destination must not be a directory."
            );
        }
        if (!canonicalRoot.exists() && !canonicalRoot.mkdirs() && !canonicalRoot.isDirectory()) {
            throw new IOException("Failed to create image cache directory.");
        }
        return canonicalResolved;
    }

    private static boolean isSymbolicLink(File file) throws IOException {
        File parent = file.getParentFile();
        File canonical = parent == null
                ? file.getCanonicalFile()
                : new File(parent.getCanonicalFile(), file.getName());
        if (!canonical.getCanonicalFile().equals(canonical)) {
            return true;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            return Files.isSymbolicLink(file.toPath());
        }
        return false;
    }

    private static boolean isAllowedBypassHost(String host) {
        if (host.equals("hitomi.la") || host.equals("tagindex.hitomi.la")) {
            return true;
        }
        String suffix = ".gold-usergeneratedcontent.net";
        if (!host.endsWith(suffix)) {
            return false;
        }
        String sub = host.substring(0, host.length() - suffix.length());
        return !sub.isEmpty() && isValidDnsHostname(host);
    }

    private static boolean isValidDnsHostname(String hostname) {
        if (hostname == null || hostname.isEmpty() || hostname.length() > MAX_DNS_HOSTNAME_LENGTH) {
            return false;
        }
        String[] labels = hostname.split("\\.", -1);
        for (String label : labels) {
            if (label.isEmpty() || label.length() > MAX_DNS_LABEL_LENGTH) {
                return false;
            }
            if (!isAsciiAlphaNum(label.charAt(0))
                    || !isAsciiAlphaNum(label.charAt(label.length() - 1))) {
                return false;
            }
            for (int i = 0; i < label.length(); i++) {
                char c = label.charAt(i);
                if (!isAsciiAlphaNum(c) && c != '-') {
                    return false;
                }
            }
        }
        return true;
    }

    private static boolean isAsciiAlphaNum(char c) {
        return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9');
    }

    private static boolean containsControlChar(String value) {
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            if ((c < 0x20 && c != '\t') || c >= 0x7f) {
                return true;
            }
        }
        return false;
    }
}
