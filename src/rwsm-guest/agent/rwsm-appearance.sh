#!/bin/zsh
# Settings > macOS > Appearance: prints what macOS has chosen as "name=value" lines.
# With a name and a value it changes that first. The values are checked by RWSM's service.
SAVED=~/"Library/Application Support/RWSM/wallpaper"   # window-reporter.js brings it back in Mac mode
# macOS lets no script write its accessibility settings, but it does obey a managed preference.
MANAGED="/Library/Managed Preferences/$(id -un)/com.apple.universalaccess.plist"

# JavaScript for Automation, given the arguments after it.
js() { local script=$1; shift; osascript -l JavaScript -e "function run(a) { $script }" "$@" >/dev/null; }
notify() {
    js "ObjC.import('Foundation'); a.forEach(function (n) {
        \$.NSDistributedNotificationCenter.defaultCenter.postNotificationNameObjectUserInfoDeliverImmediately(n, \$(), \$(), true); });" "$@"
}
g() { defaults read -g "$1" 2>/dev/null; }
put() { defaults write -g "$@"; }

case $1 in
    theme)
        # The same private calls System Settings makes: they need no permission to control other apps.
        js "ObjC.import('AppKit');
            ObjC.bindFunction('SLSSetAppearanceThemeSwitchesAutomatically', ['void', ['bool']]);
            ObjC.bindFunction('SLSSetAppearanceThemeLegacy', ['void', ['bool']]);
            \$.SLSSetAppearanceThemeSwitchesAutomatically(a[0] == 'auto');
            if (a[0] != 'auto') \$.SLSSetAppearanceThemeLegacy(a[0] == 'dark');" "$2" || exit 1 ;;
    accent)
        if [[ $2 == multicolor ]]; then defaults delete -g AppleAccentColor 2>/dev/null
        else put AppleAccentColor -int "$2" || exit 1; fi
        put AppleAquaColorVariant -int $([[ $2 == -1 ]] && echo 6 || echo 1)
        notify AppleColorPreferencesChangedNotification AppleAquaColorVariantChanged ;;
    transparency)
        on=$([[ $2 == 1 ]] && echo true || echo false)
        # RWSM asks again each time macOS comes up (macOS clears the folder at startup): only a change restarts anything.
        if [[ $(defaults read "$MANAGED" reduceTransparency 2>/dev/null) != $2 ]]; then
            sudo -n mkdir -p "${MANAGED:h}" || exit 1
            [[ -f $MANAGED ]] || sudo -n plutil -create xml1 "$MANAGED" || exit 1
            sudo -n plutil -replace reduceTransparency -bool $on "$MANAGED" && sudo -n chmod 644 "$MANAGED" || exit 1
            # Read again once cfprefsd has started again: by apps opened from then on, and the Dock.
            sudo -n killall cfprefsd
            killall Dock 2>/dev/null
        fi ;;
    glass) put NSGlassDiffusionSetting -int $([[ $2 == tinted ]] && echo 1 || echo 0) || exit 1 ;;
    icons)
        case $2 in
            default) defaults delete -g AppleIconAppearanceTheme 2>/dev/null ;;
            dark) put AppleIconAppearanceTheme RegularDark || exit 1 ;;
            clear) put AppleIconAppearanceTheme ClearAutomatic || exit 1 ;;
            tinted) put AppleIconAppearanceTheme TintedAutomatic || exit 1 ;;
        esac
        notify AppleIconAppearanceThemeChangedNotification
        killall Dock 2>/dev/null ;;
    sidebar)
        put NSTableViewDefaultSizeMode -int "$2" || exit 1
        notify AppleSideBarDefaultIconSizeChanged ;;
    scrollbars)
        put AppleShowScrollBars "$2" || exit 1
        notify AppleShowScrollBarsSettingChanged ;;
    wallpaper)
        [[ -f $2 ]] || exit 1
        # App windows have a flat backdrop instead, so there it is only kept for Mac mode.
        if [[ -e /Library/RWSM/desktop-mode ]]; then
            js "ObjC.import('AppKit');
                if (!\$.NSWorkspace.sharedWorkspace.setDesktopImageURLForScreenOptionsError(\$.NSURL.fileURLWithPath(a[0]), \$.NSScreen.mainScreen, \$(), null))
                    throw new Error('wallpaper');" "$2" || exit 1
        fi
        mkdir -p "${SAVED:h}" && print -rn -- "$2" > "$SAVED" || exit 1 ;;
esac

if [[ $(g AppleInterfaceStyleSwitchesAutomatically) == 1 ]]; then print theme=auto
elif [[ $(g AppleInterfaceStyle) == Dark ]]; then print theme=dark
else print theme=light; fi
print "accent=$(g AppleAccentColor || print multicolor)"
# Liquid Glass's choice came with 26.1.
autoload -Uz is-at-least
if is-at-least 26.1 "$(sw_vers -productVersion)"; then
    [[ $(g NSGlassDiffusionSetting) == 1 ]] && print glass=tinted || print glass=clear
fi
case $(g AppleIconAppearanceTheme) in
    RegularDark) print icons=dark ;;
    Clear*) print icons=clear ;;
    Tinted*) print icons=tinted ;;
    *) print icons=default ;;
esac
print "sidebar=$(g NSTableViewDefaultSizeMode || print 2)"
print "scrollbars=$(g AppleShowScrollBars || print Automatic)"
print "transparency=$(defaults read "$MANAGED" reduceTransparency 2>/dev/null || defaults read com.apple.universalaccess reduceTransparency 2>/dev/null || echo 0)"
print "wallpaper=$(cat "$SAVED" 2>/dev/null)"
for f in "/System/Library/Desktop Pictures/"*.heic(N); do print "picture=$f"; done
