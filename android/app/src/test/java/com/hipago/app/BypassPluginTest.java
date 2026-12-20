package com.hipago.app;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import java.io.File;
import java.io.IOException;
import java.nio.file.FileSystemException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

public class BypassPluginTest {

    @Rule
    public final TemporaryFolder tempFolder = new TemporaryFolder();

    @Test
    public void bypassUrlAllowsOnlyApprovedHttpsHosts() {
        for (String ok : new String[] {
                "https://hitomi.la/galleries/1.html",
                "https://hitomi.la:443/galleries/1.html",
                "https://tagindex.hitomi.la/global/t/e.json",
                "https://ltn.gold-usergeneratedcontent.net/gg.js",
                "https://w1.gold-usergeneratedcontent.net/123/abc.webp"
        }) {
            BypassPlugin.requireAllowedBypassUrl(ok);
        }

        for (String bad : new String[] {
                null,
                "",
                "http://hitomi.la/",
                "https://localhost/",
                "https://169.254.169.254/latest/meta-data/",
                "https://evil.hitomi.la/",
                "https://gold-usergeneratedcontent.net/",
                "https://.gold-usergeneratedcontent.net/",
                "https://a..gold-usergeneratedcontent.net/",
                "https://.a.gold-usergeneratedcontent.net/",
                "https://-bad.gold-usergeneratedcontent.net/",
                "https://bad-.gold-usergeneratedcontent.net/",
                "https://a_b.gold-usergeneratedcontent.net/",
                "https://evilgold-usergeneratedcontent.net/",
                "https://gold-usergeneratedcontent.net.evil.example/",
                "https://user@hitomi.la/",
                "https://hitomi.la:8443/",
                "https://hitomi.la/#frag"
        }) {
            try {
                BypassPlugin.requireAllowedBypassUrl(bad);
                fail("Expected URL rejection: " + bad);
            } catch (IllegalArgumentException expected) {
                // expected
            }
        }
    }

    @Test
    public void headersEnforceAllowlistDuplicatesControlCharsAndRanges() {
        assertNull(BypassPlugin.validateHeaders(null));
        assertNull(BypassPlugin.validateHeaders(Collections.<String, String>emptyMap()));

        Map<String, String> valid = new LinkedHashMap<>();
        valid.put("Range", "bytes=0-10");
        valid.put("Origin", "https://hitomi.la");
        valid.put("Referer", "https://hitomi.la/");
        valid.put("Accept", "*/*");
        valid.put("Accept-Language", "en-US,en;q=0.9");
        valid.put("User-Agent", "Mozilla/5.0");
        valid.put("Sec-Fetch-Dest", "empty");
        valid.put("Sec-Fetch-Mode", "cors");
        valid.put("Sec-Fetch-Site", "cross-site");
        Map<String, String> normalized = BypassPlugin.validateHeaders(valid);
        assertEquals("bytes=0-10", normalized.get("range"));
        assertEquals("https://hitomi.la", normalized.get("origin"));
        assertEquals("https://hitomi.la/", normalized.get("referer"));

        String[][] badPairs = new String[][] {
                { "Range", "bytes=0-" },
                { "Range", "bytes=20-10" },
                { "Range", "bytes=0-10\n" },
                { "Origin", "https://evil.example" },
                { "Referer", "https://evil.example/" },
                { "Authorization", "Bearer secret" },
                { "Cookie", "a=1" },
                { "X-Test", "ok\r\nInjected: yes" },
                { "User-Agent", "ok\0nul" },
                { "Accept", "ok\u0007bell" },
                { "Accept", "ok\u0080high" }
        };
        for (String[] pair : badPairs) {
            Map<String, String> headers = Collections.singletonMap(pair[0], pair[1]);
            try {
                BypassPlugin.validateHeaders(headers);
                fail("Expected header rejection: " + pair[0] + "=" + pair[1]);
            } catch (IllegalArgumentException expected) {
                // expected
            }
        }

        Map<String, String> duplicate = new LinkedHashMap<>();
        duplicate.put("Range", "bytes=0-1");
        duplicate.put("range", "bytes=0-1");
        try {
            BypassPlugin.validateHeaders(duplicate);
            fail("Expected duplicate header rejection");
        } catch (IllegalArgumentException expected) {
            // expected
        }

        assertTrue(BypassPlugin.isValidByteRange("bytes=0-0"));
        assertTrue(BypassPlugin.isValidByteRange("bytes=0-18446744073709551615"));
        assertFalse(BypassPlugin.isValidByteRange("bytes=0-"));
        assertFalse(BypassPlugin.isValidByteRange("bytes=10-5"));
        assertFalse(BypassPlugin.isValidByteRange("bytes=0-18446744073709551616"));
    }

    @Test
    public void cacheKeyAndDestinationStayInsideImageCacheDir() throws IOException {
        for (String ok : new String[] { "image.webp", "abc_123-9.avif", "sha256.deadbeef" }) {
            BypassPlugin.validateCacheKey(ok);
        }
        StringBuilder tooLong = new StringBuilder();
        for (int i = 0; i < 201; i++) {
            tooLong.append('a');
        }
        for (String bad : new String[] {
                null,
                "",
                ".",
                "..",
                "../image.webp",
                "a/b.webp",
                "a\\b.webp",
                "bad name.webp",
                tooLong.toString()
        }) {
            try {
                BypassPlugin.validateCacheKey(bad);
                fail("Expected cache key rejection: " + bad);
            } catch (IllegalArgumentException expected) {
                // expected
            }
        }

        File appCache = tempFolder.newFolder("cache");
        File imageCache = new File(appCache, "image-cache");
        assertTrue(imageCache.mkdirs());
        File outside = tempFolder.newFolder("other");

        File target = new File(imageCache, "abc_1.webp");
        File resolved = BypassPlugin.resolveImageCacheDestination(
                appCache, target.getAbsolutePath());
        assertEquals(target.getCanonicalFile(), resolved);

        try {
            BypassPlugin.resolveImageCacheDestination(
                    appCache, new File(outside, "abc_1.webp").getAbsolutePath());
            fail("Expected outside path rejection");
        } catch (SecurityException expected) {
            // expected
        }

        File nested = new File(imageCache, "nested");
        assertTrue(nested.mkdirs());
        try {
            BypassPlugin.resolveImageCacheDestination(
                    appCache, new File(nested, "abc_1.webp").getAbsolutePath());
            fail("Expected nested path rejection");
        } catch (SecurityException expected) {
            // expected
        }

        try {
            BypassPlugin.resolveImageCacheDestination(
                    appCache, imageCache.getAbsolutePath() + File.separator + ".."
                            + File.separator + "image-cache" + File.separator + "abc_1.webp");
            fail("Expected parent traversal rejection");
        } catch (IllegalArgumentException expected) {
            // expected
        }

        try {
            BypassPlugin.resolveImageCacheDestination(appCache, "image-cache/abc_1.webp");
            fail("Expected relative path rejection");
        } catch (IllegalArgumentException expected) {
            // expected
        }

        try {
            BypassPlugin.resolveImageCacheDestination(
                    appCache, imageCache.getAbsolutePath() + File.separator);
            fail("Expected trailing separator rejection");
        } catch (IllegalArgumentException expected) {
            // expected
        }

        try {
            BypassPlugin.resolveImageCacheDestination(
                    appCache, new File(imageCache, "abc\0.webp").getAbsolutePath());
            fail("Expected NUL byte rejection");
        } catch (IllegalArgumentException expected) {
            // expected
        }

        // Verify symlink rejection when the host OS permits symlink creation.
        File secretFile = new File(outside, "secret.txt");
        assertTrue(secretFile.createNewFile());
        Path symlinkDest = new File(imageCache, "link.webp").toPath();
        try {
            Files.createSymbolicLink(symlinkDest, secretFile.toPath());
            try {
                BypassPlugin.resolveImageCacheDestination(
                        appCache, symlinkDest.toFile().getAbsolutePath());
                fail("Expected symlink destination rejection");
            } catch (SecurityException expected) {
                // expected
            }
        } catch (UnsupportedOperationException | FileSystemException ignored) {
            // Unprivileged Windows environments may disallow symlink creation.
        }
    }
}
