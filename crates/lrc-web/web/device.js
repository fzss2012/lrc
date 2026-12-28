// 设备类别决定输入方式和控件大小，窗口宽度仍交给响应式布局处理。
export function classifyDevice({
  userAgent = "", platform = "", maxTouchPoints = 0, mobile, formFactors,
  screenWidth, screenHeight, coarse = false,
} = {}) {
  const ua = `${userAgent} ${platform}`;
  const forms = Array.isArray(formFactors) ? formFactors.map(f => String(f).toLowerCase()) : [];

  // 头显浏览器可能自报 X11 桌面或 Android 手机，手柄也可模拟鼠标。
  const headset = /PICO|Oculus|\bQuest(?:[23]S?|Pro)?\b|Wolvic|\bVive\b|ViveBrowser|VisionOS|Vision Pro|HoloLens|Android XR|\bVR\b/i;
  if (headset.test(ua) || forms.some(f => ["xr", "vr", "mr", "ar", "headset"].includes(f))) return "mr";

  if (forms.includes("tablet") || /iPad|\bTablet\b|Kindle|Silk\//i.test(ua)) return "tablet";
  if (/iPhone|iPod|Windows Phone/i.test(ua)) return "phone";
  // iPadOS 请求桌面站点时可以同时带 Macintosh UA 和 MacIntel 平台名。
  if (/Macintosh|MacIntel/i.test(ua) && maxTouchPoints > 1) return "tablet";
  if (mobile === true || forms.includes("mobile") || /\bMobile\b|\bMobi\b/i.test(ua)) return "phone";

  // 仅在有移动平台或触摸证据时才用屏幕短边（CSS 像素）辅助区分。
  const shortSide = Math.min(screenWidth, screenHeight);
  const hasSize = Number.isFinite(shortSide) && shortSide > 0;
  if (/Android|HarmonyOS/i.test(ua)) return hasSize && shortSide < 600 ? "phone" : "tablet";
  if (forms.includes("desktop") || /Windows|Win32|Win64|Macintosh|MacIntel|CrOS/i.test(ua)) return "desktop";
  if (coarse && maxTouchPoints > 0 && hasSize) return shortSide < 600 ? "phone" : "tablet";
  return "desktop";
}
