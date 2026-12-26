"""Tap locations for the vertical Faceplate bento Home, in output pixels."""

ORDER = ["music", "locomo", "recorder", "calculator", "compass", "notes", "maps",
         "arcade", "chess", "meld", "health", "pixels",
         "violet-repos", "store", "settings", "community", "ladybird", "missions"]
STUDIO_ORDER = [
    "missions", "store", "violet-repos", "arcade", "settings", "locomo", "music",
    "recorder", "compass", "calculator", "notes", "faceplate-notes", "health",
    "myviolet", "maps", "chess", "meld", "hypernova", "moonlander", "pixels",
    "community", "ladybird",
]
STEP, LEFT, TOP, SEAM = 170, 24, 80, 8

ON_HOME = {
    "music", "locomo", "recorder", "calculator", "compass", "notes",
    "faceplate-notes", "maps", "arcade", "health", "pixels", "store",
    "violet-repos", "settings", "missions", "abi64", "sounds",
}
STUDIO_ON_HOME = {
    "missions", "music", "locomo", "recorder", "calculator", "compass", "notes",
    "faceplate-notes", "arcade", "health", "store", "violet-repos", "settings",
    "myviolet", "bitchat", "abi64", "sounds",
}
GAMES = {"chess", "meld", "hypernova", "moonlander", "orbit", "stack", "bastion", "skybreak", "violetcity"}


def _cpio_file(cpio, target):
    at = 0
    while cpio[at:at + 6] == b"070701":
        size, namesize = int(cpio[at + 54:at + 62], 16), int(cpio[at + 94:at + 102], 16)
        name = cpio[at + 110:at + 110 + namesize - 1].decode()
        data = (at + 110 + namesize + 3) & ~3
        if name == "TRAILER!!!":
            break
        if name == target:
            return cpio[data:data + size].decode()
        at = (data + size + 3) & ~3
    return ""


def _titled_pairs(cpio):
    """The (name, title) pairs in the image's apps/.home, in order."""
    text = _cpio_file(cpio, "apps/.home")
    pairs = []
    for l in text.splitlines():
        if "\t" in l:
            name, title = l.split("\t", 1)
            pairs.append((name.strip(), title.strip()))
    return pairs


def titled(cpio):
    """The names in the image's apps/.home, in order."""
    return [n for n, _ in _titled_pairs(cpio)]


def manifests(cpio):
    """Built-in image app names (`@<name>` headers) from apps/.manifests."""
    text = _cpio_file(cpio, "apps/.manifests")
    return {l[1:].strip() for l in text.splitlines() if l.startswith("@") and l[1:].strip()}


def _ui_apps(cpio, studio=False):
    """Home's installed apps in ui.rs::apps order (unique, prefers music/store)."""
    listed = []
    seen = set()
    for n in titled(cpio):
        n = n.strip()
        if not n or n in ("home", "agent") or (n == "bitchat" and not studio) or n in seen:
            continue
        seen.add(n)
        listed.append(n)
    if "music" in listed:
        listed = [n for n in listed if n != "locomo"]
    if "store" in listed:
        listed = [n for n in listed if n != "violet-repos"]
    order = STUDIO_ORDER if studio else ORDER
    return [n for n in order if n in listed] + [n for n in listed if n not in order]


def apps(cpio, studio=False):
    """Visible tiles on Home matching edit.rs::Layout::visible_on on phone."""
    image = manifests(cpio) | {"community"}
    on_home = STUDIO_ON_HOME if studio else ON_HOME
    visible = [n for n in _ui_apps(cpio, studio=studio)
               if n not in GAMES and (n not in image or n in on_home)]
    if not studio:
        return visible + ["suggest-community"]
    if "missions" in visible and visible[0] != "missions":
        visible.remove("missions")
        visible.insert(0, "missions")
    if "myviolet" in visible:
        visible.remove("myviolet")
        visible.append("myviolet")
    return visible


def fresh_phone_apps(cpio, studio=False):
    """Tiles on Home before any installs or edits (home/src/edit.rs::visible_on)."""
    return apps(cpio, studio=studio)


def cells(names):
    """Home's Half tiles, two per row, including an unexpanded final odd tile."""
    return [[(i % 2) * 2, (i // 2) * 2, 2, 2] for i in range(len(names))]


def icon(index, names):
    x, y, w, h = cells(names)[index]
    return LEFT + x * STEP + (w * STEP - SEAM) // 2, TOP + y * STEP + (h * STEP - SEAM) // 2


def max_scroll(names):
    rows = max((row + height for _, row, _, height in cells(names)), default=0)
    return max(0, TOP + rows * STEP - SEAM + 56 - 1600)


# Helpers for the scripted viewers (tools/run.py runs them): put after the
# script's imports. They use the script's own tap(), until() and everything().
VIEWER = r'''
import json as _json, os as _os
HOME_ICONS = _json.loads(_os.environ.get("HOME_ICONS", "{}"))
def home_shown():
    """How many times Home has come to the front (it logs each time)."""
    return everything().count("home: shown") + everything().count("home: ready")
def leave_to_home(press=lambda: tap(100, 113), timeout=10):
    """Do `press` (an app's ‹ Home button by default) and wait for Home."""
    n = home_shown()
    press()
    until("back on Home", lambda: home_shown() > n, timeout)
HOME_SCROLL_LIMIT = int(_os.environ.get("HOME_SCROLL_LIMIT", "0"))
_home_scroll = 0
def _drag(y0, y1, settle=0.15):
    import time as _t
    x = 360
    pkt = lambda yy: bytes([9, x >> 4, yy >> 4, ((x & 15) << 4) | (yy & 15), 1, 1])
    for k in range(7):
        _os.write(1, pkt(y0 + (y1 - y0) * k // 6))
        _t.sleep(.03)
    # A cold 32-bit app warmup can stall input for several hundred ms.
    # Keep the finger still across multiple polls before releasing.
    for _ in range(4):
        _t.sleep(.085)
        _os.write(1, pkt(y1))
    _t.sleep(settle)
    _os.write(1, bytes(6))
    _t.sleep(.03)
_settings_at_bottom = False
def settings_open(label):
    global _settings_at_bottom
    import time as _t
    # Geometry of the Faceplate Settings root page, in scanout pixels (ROW_MD = 112, GAP = 48, max_scroll = 1200).
    centers = {"Wi-Fi": 400, "Bluetooth": 512, "Applications": 1008,
               "Memory": 1888, "Phone Link": 2000, "Passcode": 2160, "Date & Time": 2272, "Updates": 2432}
    y = centers[label]
    if y >= 1450:
        if not _settings_at_bottom:
            _drag(1200, 590)
            _drag(1200, 590)
            _t.sleep(0.15)
            _settings_at_bottom = True
        y -= 1180
    elif _settings_at_bottom:
        _drag(450, 1060)
        _drag(450, 1060)
        _t.sleep(0.15)
        _settings_at_bottom = False
    tap(360, y)
_home_opened_app = False
_home_shown_seen = 0
def cancel_home_open():
    """Clear the pending app-open flag when a tile tap did not leave Home."""
    global _home_opened_app
    _home_opened_app = False


def open_icon(name):
    global _home_scroll, _home_opened_app, _home_shown_seen
    if name == "agent":
        import time as _t
        open_icon("settings")
        _t.sleep(1.5)
        tap(360, 936)
        _t.sleep(.6)
        tap(360, 1200)
        return
    if name not in HOME_ICONS:
        fail(f"{name} is not on Home")
    if _home_opened_app:
        # Home preserves its scroll offset when an app closes.
        import time as _t
        until("Home back in front", lambda: home_shown() > _home_shown_seen, 15)
        _t.sleep(.05)
        _home_opened_app = False
    x, y = HOME_ICONS[name]
    # Setup::needed_for returns Ready in QEMU. Stay within the grid's
    # own scroll range even when an optional agent key adds more room.
    wanted = min(HOME_SCROLL_LIMIT, max(0, y - 800))
    # Home's Scroller::moved absorbs gesture::SLOP (10 logical = 20 output px) before scrolling.
    SLOP_PX = 20
    while abs(wanted - _home_scroll) >= 20:
        step = max(-480, min(480, wanted - _home_scroll))
        if step > 0:
            _drag(900, 900 - (step + SLOP_PX))
        else:
            _drag(400, 400 + (-step + SLOP_PX))
        _home_scroll += step
    _home_shown_seen = home_shown()
    _home_opened_app = True
    tap(x, y - _home_scroll)
'''


def viewer(script, cpio, names=None):
    """`script` with VIEWER after its imports, and the icons in its environment."""
    import json
    import os
    names = apps(cpio) if names is None else names
    os.environ["HOME_ICONS"] = json.dumps({n: icon(i, names) for i, n in enumerate(names)})
    os.environ["HOME_SCROLL_LIMIT"] = str(max_scroll(names))
    lines = script.splitlines(keepends=True)
    at = max(i for i, l in enumerate(lines) if l.startswith("import ")) + 1
    return "".join(lines[:at]) + VIEWER + "".join(lines[at:])
