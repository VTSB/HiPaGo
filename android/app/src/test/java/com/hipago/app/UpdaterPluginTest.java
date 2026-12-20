package com.hipago.app;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import android.app.DownloadManager;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Collections;
import java.util.LinkedHashSet;
import java.util.Set;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;

public class UpdaterPluginTest {

    @Test
    public void allowsOnlyPinnedGitHubReleaseApiUrls() {
        UpdaterPlugin.requireAllowedGitHubApiUrl(
                "https://api.github.com/repos/VTSB/HiPaGo/releases/latest"
        );
        UpdaterPlugin.requireAllowedGitHubApiUrl(
                "https://api.github.com/repositories/123456789/releases/latest"
        );
        for (String bad : new String[] {
                "http://api.github.com/repos/VTSB/HiPaGo/releases/latest",
                "https://evil.example/repos/VTSB/HiPaGo/releases/latest",
                "https://api.github.com:8443/repos/VTSB/HiPaGo/releases/latest",
                "https://user@api.github.com/repos/VTSB/HiPaGo/releases/latest",
                "https://api.github.com/repos/attacker/evil/releases/latest",
                "https://api.github.com/repos/VTSB/HiPaGo/releases/latest?per_page=1"
        }) {
            try {
                UpdaterPlugin.requireAllowedGitHubApiUrl(bad);
                fail("Expected rejection: " + bad);
            } catch (IllegalArgumentException expected) {
                // expected
            }
        }
    }

    @Test
    public void allowsOnlyPinnedReleaseApkUrlsAndAssets() throws Exception {
        String valid = "https://github.com/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk";
        assertEquals("1.2.3", UpdaterPlugin.requireAllowedApkUrl(valid));

        for (String bad : new String[] {
                "http://github.com/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk",
                "https://evil.example/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk",
                "https://github.com/attacker/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk",
                "https://github.com/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.4_android_universal.apk",
                "https://github.com/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk?x=1",
                "https://user@github.com/VTSB/HiPaGo/releases/download/v1.2.3/HiPaGo_1.2.3_android_universal.apk"
        }) {
            try {
                UpdaterPlugin.requireAllowedApkUrl(bad);
                fail("Expected rejection: " + bad);
            } catch (IllegalArgumentException expected) {
                // expected
            }
        }

        JSONArray assets = new JSONArray();
        JSONObject wrong = new JSONObject();
        wrong.put("name", "other.apk");
        wrong.put("browser_download_url", "https://evil.example/other.apk");
        assets.put(wrong);
        JSONObject ok = new JSONObject();
        ok.put("name", "HiPaGo_1.2.3_android_universal.apk");
        ok.put("browser_download_url", valid);
        assets.put(ok);

        assertEquals(valid, UpdaterPlugin.findApkAssetUrl(assets, "1.2.3"));
        assertNull(UpdaterPlugin.findApkAssetUrl(assets, "1.2.4"));
    }

    @Test
    public void requiresMatchingSigningCertificates() {
        Set<String> certA = new LinkedHashSet<>(Arrays.asList("deadbeef"));
        Set<String> certB = new LinkedHashSet<>(Arrays.asList("cafebabe"));

        UpdaterPlugin.requireMatchingSigningCertificates(certA, new LinkedHashSet<>(certA));

        for (Set<String>[] pair : new Set[][] {
                new Set[] { Collections.emptySet(), certA },
                new Set[] { certA, Collections.emptySet() },
                new Set[] { certA, certB }
        }) {
            try {
                UpdaterPlugin.requireMatchingSigningCertificates(pair[0], pair[1]);
                fail("Expected signing certificate rejection");
            } catch (SecurityException expected) {
                // expected
            }
        }
    }

    @Test
    public void readBoundedUtf8AndApkSizeAndTerminalStatus() throws Exception {
        byte[] small = "{\"tag_name\":\"v1.0.0\"}".getBytes(StandardCharsets.UTF_8);
        assertEquals(
                "{\"tag_name\":\"v1.0.0\"}",
                UpdaterPlugin.readBoundedUtf8(new ByteArrayInputStream(small), 64)
        );
        try {
            UpdaterPlugin.readBoundedUtf8(new ByteArrayInputStream(new byte[65]), 64);
            fail("Expected oversized metadata rejection");
        } catch (IOException expected) {
            // expected
        }

        assertFalse(UpdaterPlugin.isAllowedApkSize(-1L));
        assertFalse(UpdaterPlugin.isAllowedApkSize(0L));
        assertTrue(UpdaterPlugin.isAllowedApkSize(1L));
        assertTrue(UpdaterPlugin.isAllowedApkSize(UpdaterPlugin.MAX_APK_BYTES));
        assertFalse(UpdaterPlugin.isAllowedApkSize(UpdaterPlugin.MAX_APK_BYTES + 1L));

        assertFalse(UpdaterPlugin.isTerminalDownloadStatus(DownloadManager.STATUS_PENDING));
        assertFalse(UpdaterPlugin.isTerminalDownloadStatus(DownloadManager.STATUS_RUNNING));
        assertFalse(UpdaterPlugin.isTerminalDownloadStatus(DownloadManager.STATUS_PAUSED));
        assertTrue(UpdaterPlugin.isTerminalDownloadStatus(DownloadManager.STATUS_SUCCESSFUL));
        assertTrue(UpdaterPlugin.isTerminalDownloadStatus(DownloadManager.STATUS_FAILED));
        assertTrue(UpdaterPlugin.isTerminalDownloadStatus(-1));
    }
}
