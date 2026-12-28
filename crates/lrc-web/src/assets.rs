//! 嵌入二进制的前端静态资源。

pub struct Asset {
    pub body: &'static [u8],
    pub content_type: &'static str,
}

pub fn get(path: &str) -> Option<Asset> {
    let asset = match path {
        "/" | "/index.html" => Asset {
            body: include_bytes!("../web/index.html"),
            content_type: "text/html; charset=utf-8",
        },
        "/style.css" => Asset {
            body: include_bytes!("../web/style.css"),
            content_type: "text/css; charset=utf-8",
        },
        "/app.js" => Asset {
            body: include_bytes!("../web/app.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/session.js" => Asset {
            body: include_bytes!("../web/session.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/rtc.js" => Asset {
            body: include_bytes!("../web/rtc.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/device.js" => Asset {
            body: include_bytes!("../web/device.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/touch.js" => Asset {
            body: include_bytes!("../web/touch.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/zoom.js" => Asset {
            body: include_bytes!("../web/zoom.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/lrc.js" => Asset {
            body: include_bytes!("../web/lrc.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/keymap.js" => Asset {
            body: include_bytes!("../web/keymap.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/zstd.js" => Asset {
            body: include_bytes!("../web/zstd.js"),
            content_type: "text/javascript; charset=utf-8",
        },
        "/favicon.svg" => Asset {
            body: include_bytes!("../web/favicon.svg"),
            content_type: "image/svg+xml",
        },
        "/licenses/fzstd-LICENSE.txt" => Asset {
            body: include_bytes!("../web/licenses/fzstd-LICENSE.txt"),
            content_type: "text/plain; charset=utf-8",
        },
        _ => return None,
    };
    Some(asset)
}
