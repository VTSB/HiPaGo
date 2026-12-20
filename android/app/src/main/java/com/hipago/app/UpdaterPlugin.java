package com.hipago.app;

import android.app.DownloadManager;
import android.content.ActivityNotFoundException;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.Signature;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.Settings;

import androidx.core.content.ContextCompat;
import androidx.core.content.FileProvider;

import com.getcapacitor.JSObject;
import com.getcapacitor.Plugin;
import com.getcapacitor.PluginCall;
import com.getcapacitor.PluginMethod;
import com.getcapacitor.annotation.CapacitorPlugin;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URISyntaxException;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.MessageDigest;
import java.util.LinkedHashSet;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Capacitor plugin for in-app APK update.
 *
 * Two methods:
 *   check({owner, repo}) → {available, version?, notes?, apkUrl?}
 *     Queries the pinned VTSB/HiPaGo latest GitHub release, compares the tag
 *     (e.g. "v0.0.7") against the installed app version, validates the `.apk`
 *     asset URL, and returns it. Resolves {available:false} on any network or
 *     parse error.
 *
 *   install({apkUrl}) → {status}
 *     Validates the release APK URL, downloads via DownloadManager into the
 *     app's external-files Downloads directory, verifies archive package name,
 *     version, and signing certificate match the installed app, then fires an
 *     Intent.ACTION_VIEW with a FileProvider URI.
 */
@CapacitorPlugin(name = "Updater")
public class UpdaterPlugin extends Plugin {
    private static final String RELEASE_OWNER = "VTSB";
    private static final String RELEASE_REPO = "HiPaGo";
    private static final int MAX_RELEASE_METADATA_BYTES = 512 * 1024;
    private static final int MAX_API_REDIRECTS = 3;
    static final long MAX_APK_BYTES = 250L * 1024L * 1024L;

    private static final Pattern STABLE_VERSION = Pattern.compile("[0-9]+\\.[0-9]+\\.[0-9]+");
    private static final Pattern GITHUB_API_RELEASE_PATH = Pattern.compile(
            "^/(?:repos/VTSB/HiPaGo|repositories/[0-9]+)/releases/latest$"
    );
    private static final Pattern GITHUB_RELEASE_APK_PATH = Pattern.compile(
            "^/VTSB/HiPaGo/releases/download/v(" + STABLE_VERSION.pattern() + ")/"
                    + "HiPaGo_\\1_android_universal\\.apk$"
    );

    private final AtomicBoolean installInProgress = new AtomicBoolean(false);

    @PluginMethod
    public void check(PluginCall call) {
        final String owner = call.getString("owner");
        final String repo = call.getString("repo");
        if (!RELEASE_OWNER.equals(owner) || !RELEASE_REPO.equals(repo)) {
            call.reject("update source is pinned to " + RELEASE_OWNER + "/" + RELEASE_REPO);
            return;
        }
        new Thread(() -> {
            try {
                String currentUrl = "https://api.github.com/repos/"
                        + RELEASE_OWNER + "/" + RELEASE_REPO + "/releases/latest";
                int code = -1;
                String responseBody = null;
                for (int redirects = 0; redirects <= MAX_API_REDIRECTS; redirects++) {
                    requireAllowedGitHubApiUrl(currentUrl);
                    URL url = new URL(currentUrl);
                    HttpURLConnection conn = (HttpURLConnection) url.openConnection();
                    try {
                        conn.setInstanceFollowRedirects(false);
                        conn.setRequestProperty("Accept", "application/vnd.github+json");
                        // A user-initiated "Check for updates" must always hit the network
                        // fresh — never serve a cached "no newer version" body that only
                        // clears on app restart. Disable any HTTP response cache and ask
                        // intermediaries to revalidate.
                        conn.setUseCaches(false);
                        conn.setRequestProperty("Cache-Control", "no-cache");
                        conn.setConnectTimeout(10000);
                        conn.setReadTimeout(15000);

                        code = conn.getResponseCode();
                        if (code == 301 || code == 302 || code == 303 || code == 307 || code == 308) {
                            String location = conn.getHeaderField("Location");
                            if (location == null || location.isEmpty() || containsControlChar(location)) {
                                throw new IOException("GitHub release redirect missing Location header");
                            }
                            currentUrl = new URL(url, location).toString();
                            requireAllowedGitHubApiUrl(currentUrl);
                            continue;
                        }
                        if (code == 200) {
                            try (InputStream in = conn.getInputStream()) {
                                responseBody = readBoundedUtf8(in, MAX_RELEASE_METADATA_BYTES);
                            }
                        }
                        break;
                    } finally {
                        conn.disconnect();
                    }
                }

                if (code != 200 || responseBody == null) {
                    JSObject ret = new JSObject();
                    ret.put("available", false);
                    ret.put("error", "GitHub release check failed with HTTP " + code);
                    call.resolve(ret);
                    return;
                }

                JSONObject json = new JSONObject(responseBody);
                String tag = json.optString("tag_name", "");
                String remoteVer = tag.startsWith("v") ? tag.substring(1) : tag;
                String currentVer = getCurrentVersion();
                if (remoteVer.isEmpty() || !isNewer(remoteVer, currentVer)) {
                    JSObject ret = new JSObject();
                    ret.put("available", false);
                    call.resolve(ret);
                    return;
                }

                String apkUrl = findApkAssetUrl(json.optJSONArray("assets"), remoteVer);
                if (apkUrl == null) {
                    JSObject ret = new JSObject();
                    ret.put("available", false);
                    ret.put("reason", "no verified .apk asset in release");
                    call.resolve(ret);
                    return;
                }

                JSObject ret = new JSObject();
                ret.put("available", true);
                ret.put("version", remoteVer);
                ret.put("notes", json.optString("body", ""));
                ret.put("apkUrl", apkUrl);
                call.resolve(ret);
            } catch (Exception e) {
                JSObject ret = new JSObject();
                ret.put("available", false);
                ret.put("error", e.getMessage() != null ? e.getMessage() : e.toString());
                call.resolve(ret);
            }
        }).start();
    }

    @PluginMethod
    public void install(PluginCall call) {
        final String apkUrl = call.getString("apkUrl");
        final String expectedVersion;
        try {
            expectedVersion = requireAllowedApkUrl(apkUrl);
        } catch (IllegalArgumentException invalidUrl) {
            call.reject(invalidUrl.getMessage(), invalidUrl);
            return;
        }
        final Context ctx = getContext();
        final Context appCtx = ctx.getApplicationContext();
        if (!installInProgress.compareAndSet(false, true)) {
            call.reject("an update download is already in progress");
            return;
        }
        boolean receiverRegistered = false;
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    && !ctx.getPackageManager().canRequestPackageInstalls()) {
                openUnknownSourcesSettings(ctx);
                JSObject ret = new JSObject();
                ret.put("status", "permission_required");
                call.resolve(ret);
                return;
            }

            File dlDir = appCtx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
            if (dlDir == null) {
                call.reject("external files dir unavailable");
                return;
            }
            final File apkFile = new File(dlDir, "hipago-update.apk");
            if (!removeStaleApk(apkFile)) {
                call.reject("failed to remove stale update APK");
                return;
            }

            DownloadManager.Request req = new DownloadManager.Request(Uri.parse(apkUrl));
            req.setTitle("HiPaGo update");
            req.setDescription("Downloading new APK…");
            req.setMimeType("application/vnd.android.package-archive");
            req.setDestinationUri(Uri.fromFile(apkFile));
            req.setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE);

            DownloadManager dm = (DownloadManager) appCtx.getSystemService(Context.DOWNLOAD_SERVICE);
            if (dm == null) {
                call.reject("DownloadManager unavailable");
                return;
            }
            final long downloadId = dm.enqueue(req);

            final AtomicBoolean finished = new AtomicBoolean(false);
            final BroadcastReceiver onComplete = new BroadcastReceiver() {
                @Override
                public void onReceive(Context c, Intent i) {
                    long completedId = i.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1);
                    if (completedId != downloadId) {
                        return;
                    }
                    int status = queryDownloadStatus(dm, downloadId);
                    if (!isTerminalDownloadStatus(status)) {
                        return;
                    }
                    if (!finished.compareAndSet(false, true)) {
                        return;
                    }
                    try {
                        appCtx.unregisterReceiver(this);
                    } catch (IllegalArgumentException ignored) {
                        // Already unregistered; safe to ignore.
                    }

                    try {
                        if (status != DownloadManager.STATUS_SUCCESSFUL) {
                            removeStaleApk(apkFile);
                            call.reject("download failed");
                            return;
                        }

                        if (!apkFile.exists() || !isAllowedApkSize(apkFile.length())) {
                            removeStaleApk(apkFile);
                            call.reject("downloaded APK missing, empty, or too large");
                            return;
                        }
                        try {
                            validateDownloadedApk(appCtx, apkFile, expectedVersion);
                        } catch (Exception invalidApk) {
                            removeStaleApk(apkFile);
                            call.reject(
                                    "downloaded APK validation failed: " + invalidApk.getMessage(),
                                    invalidApk
                            );
                            return;
                        }

                        Uri apkUri = FileProvider.getUriForFile(
                                appCtx,
                                appCtx.getPackageName() + ".fileprovider",
                                apkFile);
                        Intent install = new Intent(Intent.ACTION_VIEW);
                        install.setDataAndType(apkUri, "application/vnd.android.package-archive");
                        install.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                                | Intent.FLAG_ACTIVITY_NEW_TASK);
                        try {
                            appCtx.startActivity(install);
                            JSObject ret = new JSObject();
                            ret.put("status", "installer_started");
                            call.resolve(ret);
                        } catch (Exception e) {
                            call.reject("installer launch failed: "
                                    + (e.getMessage() != null ? e.getMessage() : e.toString()), e);
                        }
                    } finally {
                        installInProgress.set(false);
                    }
                }
            };
            IntentFilter filter = new IntentFilter(DownloadManager.ACTION_DOWNLOAD_COMPLETE);
            ContextCompat.registerReceiver(appCtx, onComplete, filter, ContextCompat.RECEIVER_EXPORTED);
            receiverRegistered = true;

            startProgressPolling(dm, downloadId, reason -> {
                if (!finished.compareAndSet(false, true)) {
                    return;
                }
                try {
                    appCtx.unregisterReceiver(onComplete);
                } catch (IllegalArgumentException ignored) {
                    // Already unregistered; safe to ignore.
                }
                removeStaleApk(apkFile);
                installInProgress.set(false);
                call.reject(reason);
            });
        } catch (Exception e) {
            call.reject("install failed: " + (e.getMessage() != null ? e.getMessage() : e.toString()), e);
        } finally {
            if (!receiverRegistered) {
                installInProgress.set(false);
            }
        }
    }

    private interface InstallAbortCallback {
        void onAbort(String reason);
    }

    private void startProgressPolling(
            final DownloadManager dm,
            final long downloadId,
            final InstallAbortCallback onAbort
    ) {
        new Thread(() -> {
            while (true) {
                int status = -1;
                long soFar = -1;
                long total = -1;
                DownloadManager.Query q = new DownloadManager.Query().setFilterById(downloadId);
                try (Cursor c = dm.query(q)) {
                    if (c == null || !c.moveToFirst()) {
                        onAbort.onAbort("download cancelled or removed");
                        return;
                    }
                    int si = c.getColumnIndex(DownloadManager.COLUMN_STATUS);
                    int bi = c.getColumnIndex(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR);
                    int ti = c.getColumnIndex(DownloadManager.COLUMN_TOTAL_SIZE_BYTES);
                    if (si >= 0) status = c.getInt(si);
                    if (bi >= 0) soFar = c.getLong(bi);
                    if (ti >= 0) total = c.getLong(ti);
                } catch (Exception e) {
                    onAbort.onAbort("download status check failed");
                    return;
                }

                if (status == DownloadManager.STATUS_SUCCESSFUL) {
                    emitProgress(100);
                    return;
                }
                if (status == DownloadManager.STATUS_FAILED) {
                    return;
                }
                if (total > MAX_APK_BYTES || soFar > MAX_APK_BYTES) {
                    dm.remove(downloadId);
                    onAbort.onAbort("downloaded APK exceeded maximum allowed size");
                    return;
                }
                if (total > 0 && soFar >= 0) {
                    long pct = (soFar * 100L) / total;
                    emitProgress((int) Math.max(0, Math.min(100, pct)));
                }

                try {
                    Thread.sleep(300);
                } catch (InterruptedException e) {
                    return;
                }
            }
        }).start();
    }

    private void emitProgress(int percent) {
        JSObject ev = new JSObject();
        ev.put("percent", percent);
        notifyListeners("downloadProgress", ev);
    }

    private static void openUnknownSourcesSettings(Context ctx) {
        Intent intent = new Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:" + ctx.getPackageName()));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            ctx.startActivity(intent);
        } catch (ActivityNotFoundException e) {
            Intent fallback = new Intent(Settings.ACTION_SECURITY_SETTINGS);
            fallback.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            ctx.startActivity(fallback);
        }
    }

    static void requireAllowedGitHubApiUrl(String rawUrl) {
        URI uri = parseHierarchicalHttpsUri(rawUrl, "GitHub API URL");
        String host = normalizedHost(uri, "GitHub API URL");
        if (!host.equals("api.github.com")) {
            throw new IllegalArgumentException("GitHub API URL host is not allowed: " + host);
        }
        if (uri.getRawQuery() != null) {
            throw new IllegalArgumentException("GitHub API URL must not contain a query string.");
        }
        String rawPath = uri.getRawPath();
        if (rawPath == null || !GITHUB_API_RELEASE_PATH.matcher(rawPath).matches()) {
            throw new IllegalArgumentException("GitHub API URL path is not allowed: " + rawPath);
        }
    }

    static String requireAllowedApkUrl(String rawUrl) {
        URI uri = parseHierarchicalHttpsUri(rawUrl, "APK URL");
        String host = normalizedHost(uri, "APK URL");
        if (!host.equals("github.com")) {
            throw new IllegalArgumentException("APK URL host is not allowed: " + host);
        }
        if (uri.getRawQuery() != null) {
            throw new IllegalArgumentException("APK URL must not contain a query string.");
        }
        String rawPath = uri.getRawPath();
        if (rawPath == null) {
            throw new IllegalArgumentException("APK URL path is missing.");
        }
        Matcher matcher = GITHUB_RELEASE_APK_PATH.matcher(rawPath);
        if (!matcher.matches()) {
            throw new IllegalArgumentException("APK URL path is not allowed: " + rawPath);
        }
        return matcher.group(1);
    }

    static void requireMatchingSigningCertificates(
            Set<String> installedDigests,
            Set<String> archiveDigests
    ) {
        if (installedDigests == null || installedDigests.isEmpty()) {
            throw new SecurityException("installed app signing certificates could not be read");
        }
        if (archiveDigests == null || archiveDigests.isEmpty()) {
            throw new SecurityException("downloaded APK has no signing certificates");
        }
        if (!installedDigests.equals(archiveDigests)) {
            throw new SecurityException(
                    "downloaded APK signing certificate does not match installed app"
            );
        }
    }

    private static URI parseHierarchicalHttpsUri(String rawUrl, String label) {
        if (rawUrl == null || rawUrl.isEmpty()) {
            throw new IllegalArgumentException(label + " is required.");
        }
        final URI uri;
        try {
            uri = new URI(rawUrl);
        } catch (URISyntaxException e) {
            throw new IllegalArgumentException(label + " is invalid.", e);
        }
        if (uri.isOpaque() || !"https".equalsIgnoreCase(uri.getScheme())) {
            throw new IllegalArgumentException(label + " must use HTTPS.");
        }
        if (uri.getRawUserInfo() != null || uri.getRawFragment() != null) {
            throw new IllegalArgumentException(label + " must not contain user info or fragment.");
        }
        int port = uri.getPort();
        if (port != -1 && port != 443) {
            throw new IllegalArgumentException(label + " must use HTTPS port 443.");
        }
        return uri;
    }

    private static String normalizedHost(URI uri, String label) {
        String host = uri.getHost();
        if (host == null || host.isEmpty()) {
            throw new IllegalArgumentException(label + " must contain a host.");
        }
        return host.toLowerCase(Locale.ROOT);
    }

    static String readBoundedUtf8(InputStream in, int maxBytes) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buffer = new byte[8192];
        int total = 0;
        int read;
        while ((read = in.read(buffer)) != -1) {
            if (read > maxBytes - total) {
                throw new IOException("GitHub release metadata exceeded maximum size");
            }
            out.write(buffer, 0, read);
            total += read;
        }
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    static boolean isTerminalDownloadStatus(int status) {
        return status == DownloadManager.STATUS_SUCCESSFUL
                || status == DownloadManager.STATUS_FAILED
                || status < 0;
    }

    static boolean isAllowedApkSize(long sizeBytes) {
        return sizeBytes > 0 && sizeBytes <= MAX_APK_BYTES;
    }

    static boolean removeStaleApk(File apkFile) {
        if (apkFile == null) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                && Files.isSymbolicLink(apkFile.toPath())) {
            return apkFile.delete() && !Files.isSymbolicLink(apkFile.toPath());
        }
        return !apkFile.exists() || (apkFile.delete() && !apkFile.exists());
    }

    private static boolean containsControlChar(String value) {
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            if (c < 0x20 || c >= 0x7f) {
                return true;
            }
        }
        return false;
    }

    private static int queryDownloadStatus(DownloadManager dm, long downloadId) {
        DownloadManager.Query query = new DownloadManager.Query().setFilterById(downloadId);
        try (Cursor cursor = dm.query(query)) {
            if (cursor == null || !cursor.moveToFirst()) {
                return -1;
            }
            int statusIndex = cursor.getColumnIndex(DownloadManager.COLUMN_STATUS);
            if (statusIndex < 0) {
                return -1;
            }
            return cursor.getInt(statusIndex);
        }
    }

    static String findApkAssetUrl(JSONArray assets, String expectedVersion) {
        if (assets == null || expectedVersion == null || expectedVersion.isEmpty()) {
            return null;
        }
        String expectedName = "HiPaGo_" + expectedVersion + "_android_universal.apk";
        for (int i = 0; i < assets.length(); i++) {
            JSONObject a = assets.optJSONObject(i);
            if (a == null) {
                continue;
            }
            String name = a.optString("name", "");
            if (!expectedName.equals(name)) {
                continue;
            }
            String url = a.optString("browser_download_url", "");
            try {
                if (expectedVersion.equals(requireAllowedApkUrl(url))) {
                    return url;
                }
            } catch (IllegalArgumentException ignored) {
                // Reject unexpected asset URLs.
            }
        }
        return null;
    }

    @SuppressWarnings("deprecation")
    private static void validateDownloadedApk(
            Context ctx,
            File apkFile,
            String expectedVersion
    ) throws Exception {
        PackageManager packageManager = ctx.getPackageManager();
        int flags = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
                ? PackageManager.GET_SIGNING_CERTIFICATES
                : PackageManager.GET_SIGNATURES;
        PackageInfo archive = packageManager.getPackageArchiveInfo(apkFile.getAbsolutePath(), flags);
        if (archive == null) {
            throw new Exception("package archive could not be parsed");
        }
        PackageInfo installed = packageManager.getPackageInfo(ctx.getPackageName(), flags);
        if (!ctx.getPackageName().equals(archive.packageName)) {
            throw new SecurityException("downloaded APK package name mismatch");
        }
        if (expectedVersion != null && !expectedVersion.equals(archive.versionName)) {
            throw new SecurityException("downloaded APK version mismatch");
        }
        if (packageVersionCode(archive) < packageVersionCode(installed)) {
            throw new SecurityException("downloaded APK version code downgrade rejected");
        }
        requireMatchingSigningCertificates(
                extractSigningCertDigests(installed),
                extractSigningCertDigests(archive)
        );
    }

    @SuppressWarnings("deprecation")
    private static Set<String> extractSigningCertDigests(PackageInfo info) throws Exception {
        Signature[] signatures;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && info.signingInfo != null) {
            signatures = info.signingInfo.getApkContentsSigners();
        } else {
            signatures = info.signatures;
        }
        Set<String> digests = new LinkedHashSet<>();
        if (signatures == null) {
            return digests;
        }
        MessageDigest sha256 = MessageDigest.getInstance("SHA-256");
        for (Signature sig : signatures) {
            if (sig == null) {
                continue;
            }
            byte[] hash = sha256.digest(sig.toByteArray());
            StringBuilder hex = new StringBuilder(hash.length * 2);
            for (byte b : hash) {
                hex.append(String.format(Locale.ROOT, "%02x", b & 0xff));
            }
            digests.add(hex.toString());
        }
        return digests;
    }

    private static long packageVersionCode(PackageInfo info) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            return info.getLongVersionCode();
        }
        return info.versionCode;
    }

    private static boolean isNewer(String remote, String current) {
        String[] r = remote.split("\\.");
        String[] c = current.split("\\.");
        int n = Math.max(r.length, c.length);
        for (int i = 0; i < n; i++) {
            int ri = parseIntSafe(i < r.length ? r[i] : "0");
            int ci = parseIntSafe(i < c.length ? c[i] : "0");
            if (ri > ci) return true;
            if (ri < ci) return false;
        }
        return false;
    }

    private String getCurrentVersion() throws Exception {
        Context ctx = getContext();
        PackageInfo info = ctx.getPackageManager().getPackageInfo(ctx.getPackageName(), 0);
        return info.versionName != null ? info.versionName : "0.0.0";
    }

    private static int parseIntSafe(String s) {
        try {
            return Integer.parseInt(s);
        } catch (NumberFormatException e) {
            return 0;
        }
    }
}
