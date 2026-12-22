package ca.sekhrit.tms;

import android.graphics.Bitmap;
import android.os.Build;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import com.getcapacitor.Bridge;
import com.getcapacitor.BridgeWebViewClient;
import java.io.FilterInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.Locale;

/** Keep the existing origin/session when the server cannot supply a document. */
public class TmsWebViewClient extends BridgeWebViewClient {
    private final Bridge tmsBridge;

    public TmsWebViewClient(Bridge bridge) {
        super(bridge);
        tmsBridge = bridge;
    }

    @Override
    public void onPageStarted(WebView view, String url, Bitmap favicon) {
        MainActivity.clearPipForNavigation();
        super.onPageStarted(view, url, favicon);
    }

    /**
     * Android kills the whole app when a WebView renderer dies unhandled.
     * Rebuild the activity instead, and keep the reason so it reaches the logs.
     */
    @Override
    public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
        boolean crashed = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && detail.didCrash();
        android.util.Log.e("TmsWebView", "Renderer gone, crashed=" + crashed);
        return MainActivity.recoverFromRendererLoss(view, crashed ? "crash" : "killed");
    }

    private WebResourceResponse shell() throws Exception {
        InputStream html = tmsBridge.getContext().getAssets().open("public/index.html");
        return new WebResourceResponse("text/html", "UTF-8",
            tmsBridge.getLocalServer().getJavaScriptInjectedStream(html));
    }

    /** WebView closes the stream it is given; release the connection with it. */
    private static InputStream disconnectOnClose(HttpURLConnection connection) throws IOException {
        return new FilterInputStream(connection.getInputStream()) {
            @Override
            public void close() throws IOException {
                try {
                    super.close();
                } finally {
                    connection.disconnect();
                }
            }
        };
    }

    @Override
    public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
        String path = request.getUrl().getPath();
        String server = tmsBridge.getServerUrl();
        boolean appOrigin = server != null && android.net.Uri.parse(server).getAuthority().equals(request.getUrl().getAuthority());
        String host = request.getUrl().getHost();
        boolean localOrigin = host != null && host.equals(tmsBridge.getHost());
        if (path == null) return super.shouldInterceptRequest(view, request);
        if (!appOrigin && !localOrigin) return super.shouldInterceptRequest(view, request);
        try {
            if (path.startsWith("/app-shell-assets/")) {
                String mime = path.endsWith(".css") ? "text/css" : "application/javascript";
                return new WebResourceResponse(mime, "UTF-8", tmsBridge.getContext().getAssets().open("public" + path));
            }
            if (request.isForMainFrame() && request.getMethod().equals("GET")) {
                if (localOrigin || path.equals("/index.html") || path.equals("/offline.html")) return shell();
                HttpURLConnection connection = null;
                try {
                    connection = (HttpURLConnection) new URL(request.getUrl().toString()).openConnection();
                    connection.setConnectTimeout(4000);
                    connection.setReadTimeout(4000);
                    for (var header : request.getRequestHeaders().entrySet()) connection.setRequestProperty(header.getKey(), header.getValue());
                    // Android leaves cookies out of an intercepted request and
                    // would drop the ones in this response.
                    CookieManager cookies = CookieManager.getInstance();
                    String cookie = cookies.getCookie(request.getUrl().toString());
                    if (cookie != null) connection.setRequestProperty("Cookie", cookie);
                    int status = connection.getResponseCode();
                    for (var header : connection.getHeaderFields().entrySet()) {
                        if (!"Set-Cookie".equalsIgnoreCase(header.getKey())) continue;
                        for (String value : header.getValue()) cookies.setCookie(connection.getURL().toString(), value);
                    }
                    if (status >= 500) { connection.disconnect(); return shell(); }
                    if (status >= 400) { connection.disconnect(); return super.shouldInterceptRequest(view, request); }
                    String type = connection.getContentType();
                    if (type != null && !type.toLowerCase(Locale.ROOT).startsWith("text/html")) {
                        connection.disconnect();
                        return super.shouldInterceptRequest(view, request);
                    }
                    return new WebResourceResponse("text/html", "UTF-8",
                        tmsBridge.getLocalServer().getJavaScriptInjectedStream(disconnectOnClose(connection)));
                } catch (Exception unavailable) {
                    if (connection != null) connection.disconnect();
                    return shell();
                }
            }
        } catch (Exception unavailableAsset) {
            android.util.Log.e("TmsOffline", "Could not load bundled React app", unavailableAsset);
        }
        return super.shouldInterceptRequest(view, request);
    }
}
