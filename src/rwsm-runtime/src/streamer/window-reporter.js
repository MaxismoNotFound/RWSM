// Runs in macOS (osascript, over SSH) and reports the windows. Prints "S <width> <height> [menu bar height]"
// once, "A 1" or "A 0" when Setup Assistant opens or closes, "C <base64>" when text is copied, "W <list>" when
// the windows change and now and then, else "K". Entries are wid|pid|layer|x|y|w|h|owner|bundle|parent,
// separated by ';', the backmost first. "R" asks for a new reporter. Ends with the SSH session.
ObjC.import('CoreGraphics'); ObjC.import('AppKit');
// Declared as returning an object, so the list can be released below: JXA never does, and the
// reporter grew by ~200 MB an hour.
ObjC.bindFunction('CGWindowListCopyWindowInfo', ['id', ['unsigned int', 'unsigned int']]);
// The window each one is attached to (a sheet, popover or list), 0 for none: only WindowServer's
// own interface tells. Empty where a macOS doesn't have it.
var parents = function () { return {}; };
try {
  ObjC.bindFunction('CGSMainConnectionID', ['int', []]);
  ObjC.bindFunction('SLSWindowQueryWindows', ['id', ['int', 'id', 'int']]);
  ObjC.bindFunction('SLSWindowQueryResultCopyWindows', ['id', ['id']]);
  ObjC.bindFunction('SLSWindowIteratorAdvance', ['bool', ['id']]);
  ObjC.bindFunction('SLSWindowIteratorGetWindowID', ['unsigned int', ['id']]);
  ObjC.bindFunction('SLSWindowIteratorGetParentID', ['unsigned int', ['id']]);
  parents = function (ids) {
    var p = {};
    try {
      var q = $.SLSWindowQueryWindows($.CGSMainConnectionID(), $(ids), ids.length);
      if (!q || q.isNil()) return p;
      var it = $.SLSWindowQueryResultCopyWindows(q);
      if (it && !it.isNil()) {
        while ($.SLSWindowIteratorAdvance(it)) p[$.SLSWindowIteratorGetWindowID(it)] = $.SLSWindowIteratorGetParentID(it);
        it.release;
      }
      q.release;
    } catch (e) {}
    return p;
  };
} catch (e) {}
var so = $.NSFileHandle.fileHandleWithStandardOutput;
function out(s) { so.writeData($(s + "\n").dataUsingEncoding($.NSUTF8StringEncoding)); }
// The runtime's desktop is one flat colour. Nothing else is ever shown, and the host turns
// that colour transparent where it shows through a window's rounded corners. Not in desktop mode.
if (!desktopMode) try {
  var dir = "/Users/rwsm/Library/Application Support/RWSM", png = dir + "/backdrop.png";
  var fm = $.NSFileManager.defaultManager;
  fm.createDirectoryAtPathWithIntermediateDirectoriesAttributesError(dir, true, $(), null);
  if (!fm.fileExistsAtPath(png)) {
    var rep = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
      null, 8, 8, 8, 3, false, false, "NSDeviceRGBColorSpace", 0, 0);
    var c = $.NSColor.colorWithDeviceRedGreenBlueAlpha(18/255, 20/255, 22/255, 1);
    for (var y = 0; y < 8; y++) for (var x = 0; x < 8; x++) rep.setColorAtXY(c, x, y);
    rep.representationUsingTypeProperties(4 /* PNG */, $()).writeToFileAtomically(png, true);
  }
  var u = $.NSURL.fileURLWithPath(png), ws = $.NSWorkspace.sharedWorkspace, sc = $.NSScreen.mainScreen;
  var cur = ws.desktopImageURLForScreen(sc);
  if (!cur || cur.isNil() || ObjC.unwrap(cur.path) != png) ws.setDesktopImageURLForScreenOptionsError(u, sc, $(), null);
} catch (e) {}
var f = $.NSScreen.mainScreen.frame, vf = $.NSScreen.mainScreen.visibleFrame;
var mh = Math.round(f.size.height - (vf.origin.y + vf.size.height));
out("S " + Math.round(f.size.width) + " " + Math.round(f.size.height) + (mh >= 18 && mh <= 44 ? " " + mh : ""));
var skip = {"Window Server":1,"Dock":1,"SystemUIServer":1,"Control Center":1,"Spotlight":1,
  "Notification Center":1,"NotificationCenter":1,"WindowManager":1,"Wallpaper":1,"loginwindow":1,
  "TextInputMenuAgent":1,"TextInputSwitcher":1,"universalAccessAuthWarn":1,"CursorUIViewService":1,
  "KeyboardSetupAssistant":1,"Installer Progress":1};
var bundles = {};
function bid(pid) {
  if (bundles[pid] !== undefined) return bundles[pid];
  var a = $.NSRunningApplication.runningApplicationWithProcessIdentifier(pid);
  var b = (a && a.bundleIdentifier && !a.bundleIdentifier.isNil()) ? ObjC.unwrap(a.bundleIdentifier) : "";
  if (a && a.executableURL && !a.executableURL.isNil() && ObjC.unwrap(a.executableURL.lastPathComponent) === "talagentd") b = "__RWSM_RESTORE_PLACEHOLDER__";
  if (b) bundles[pid] = b; return b;
}
var last = "", n = 0, lastSetup = null, iter = 0;
// The pasteboard's changeCount never changes in this process (no run loop takes its
// notifications: Mac copies never reached Windows), so the text itself is compared,
// by its length and hash, a few times a second.
var pb = $.NSPasteboard.generalPasteboard, pbKey = null, pbTick = 0;
function pbText() { var t = pb.stringForType("public.utf8-plain-text"); return (t && !t.isNil()) ? t : null; }
(function () { var t = pbText(); pbKey = t ? t.length + ":" + t.hash : ""; })();
while (true) {
  if (++pbTick % 6 == 0) {
    var t = pbText(), key = t ? t.length + ":" + t.hash : "";
    if (key != pbKey) {                           // the app copied something: send it to Windows
      pbKey = key;
      if (t && t.length > 0 && t.length < 1000000)
        out("C " + ObjC.unwrap(t.dataUsingEncoding($.NSUTF8StringEncoding).base64EncodedStringWithOptions(0)));
    }
  }
  var info = $.CGWindowListCopyWindowInfo(1 | 16, 0), l = [];
  if (info && !info.isNil()) { l = ObjC.deepUnwrap(info) || []; info.release; }
  var r = [], setup = false;
  for (var i = l.length - 1; i >= 0; i--) {   // back to front
    var w = l[i], L = w.kCGWindowLayer, o = w.kCGWindowOwnerName || "";
    if (L >= 0 && L < 500 && w.kCGWindowAlpha !== 0 &&
        (o === "Setup Assistant" || o === "SetupAssistantSpringboard")) setup = true;
    // App windows, panels and menus (up to 101); never macOS's own overlays above that (the
    // first-login "Installer Progress" Apple logo is at 993-996 and covers the whole screen).
    if (L < 0 || L >= 500 || L == 20 || L == 24 || L == 25) continue;
    if (skip[o] || w.kCGWindowAlpha === 0 || (L >= 20 && w.kCGWindowAlpha < 0.95)) continue;
    var b = w.kCGWindowBounds;
    if (b.Width < 24 || b.Height < 16) continue;
    if (b.Width > 2 * f.size.width || b.Height > 2 * f.size.height) continue;   // backdrops, not windows
    var bundle = bid(w.kCGWindowOwnerPID);
    if (bundle === "__RWSM_RESTORE_PLACEHOLDER__") continue; // frozen session previews are not app windows
    r.push([w.kCGWindowNumber, w.kCGWindowOwnerPID, L, Math.round(b.X), Math.round(b.Y),
            Math.round(b.Width), Math.round(b.Height), o.replace(/[|;]/g, " "), bundle].join("|"));
  }
  if (setup !== lastSetup) { out("A " + (setup ? "1" : "0")); lastSetup = setup; }
  var s = r.join(";");
  if (s != last || ++n % 80 == 0) {
    last = s;
    var p = parents(r.map(function (e) { return parseInt(e); }));
    out("W " + r.map(function (e) { var a = p[parseInt(e)]; return e + "|" + (a === undefined ? "" : a); }).join(";"));
  } else out("K");
  // CGWindowListCopyWindowInfo's arrays are never freed in JXA (~3.5 MB a minute): hand over to
  // a fresh reporter every 10 minutes. RWSM starts the next one without dropping any window.
  if (++iter >= 12000) { out("R"); break; }
  delay(0.05);
}
