package com.hipago.app;

import android.os.Bundle;
import android.webkit.WebSettings;
import android.webkit.WebView;

import androidx.activity.OnBackPressedCallback;

import com.getcapacitor.BridgeActivity;

public class MainActivity extends BridgeActivity {
    @Override
    public void onCreate(Bundle savedInstanceState) {
        registerPlugin(BypassPlugin.class);
        registerPlugin(UpdaterPlugin.class);
        registerPlugin(ReaderZoomPlugin.class);
        registerPlugin(PublicLibraryPlugin.class);
        registerPlugin(DownloadWorkerPlugin.class);
        registerPlugin(SecureScreenPlugin.class);
        super.onCreate(savedInstanceState);
        hardenWebViewSettings();
        installBackButtonHandler();
        installBypassInterceptor();
    }

    @SuppressWarnings("deprecation")
    private void hardenWebViewSettings() {
        if (bridge == null || bridge.getWebView() == null) {
            return;
        }
        WebSettings settings = bridge.getWebView().getSettings();
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setAllowFileAccessFromFileURLs(false);
        settings.setAllowUniversalAccessFromFileURLs(false);
        settings.setGeolocationEnabled(false);
        settings.setJavaScriptCanOpenWindowsAutomatically(false);
        settings.setSupportMultipleWindows(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
    }

    /**
     * Route hitomi/CDN requests through bypass-core at the WebView layer so the
     * app can load them as ordinary {@code <img>}/{@code fetch()} resources
     * (see {@link BypassWebViewClient}). Extends Capacitor's own client, so local
     * app assets and routing are preserved.
     */
    private void installBypassInterceptor() {
        if (bridge != null && bridge.getWebView() != null) {
            bridge.getWebView().setWebViewClient(new BypassWebViewClient(bridge));
        }
    }

    private void installBackButtonHandler() {
        getOnBackPressedDispatcher().addCallback(this, new OnBackPressedCallback(true) {
            @Override
            public void handleOnBackPressed() {
                handleNativeBackButton();
            }
        });
    }

    private void handleNativeBackButton() {
        if (bridge == null || bridge.getWebView() == null) {
            finish();
            return;
        }

        WebView webView = bridge.getWebView();
        webView.evaluateJavascript(
                "(function(){try{return !!(window.__hipagoHandleAndroidBack&&window.__hipagoHandleAndroidBack());}catch(e){return false;}})();",
                handled -> {
                    if (!"true".equals(handled)) {
                        finish();
                    }
                });
    }
}
