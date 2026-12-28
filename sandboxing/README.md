# Sandboxing in AppManager

Sandboxing runs an AppImage with its own home folder and limited access to your
files, devices and desktop services. You choose the access each app needs. It
reduces what an app can reach, but does not guarantee that an app is trustworthy.

## Getting started

Open an app's details, then **Privacy & Security**, and choose a profile:

- **Standard** allows network, sound, notifications and the Downloads folder, and
  shows the app on Wayland, or on X11 in an X11 session. Other personal folders
  stay hidden until you grant them.
- **Strict** disables those permissions. It still keeps hardware acceleration,
  media controls, tray integration and accessibility, as Standard does.
- **Custom** appears when your changes no longer match a preset or a saved
  template.
- **AppHub**, when available, restores the app's downloaded store template without
  an internet connection. Folders you added stay granted.
- **Flathub**, when Flathub also publishes the app, applies the permissions
  Flathub lists for it after you review them. See
  [Permissions from Flathub](#permissions-from-flathub).
- **Off** runs the app without AppManager's sandbox.

Accessibility is on by default and has its own switch; an AppHub template can
turn it off. Media controls and tray integration are automatic unless the template
disables them. Host themes, icons, fonts and desktop settings are shared read-only
so sandboxed apps keep your desktop appearance.

**Screen Sharing**, off in both presets, lets an app ask the desktop to share a
screen or window, for example in video calls. It never gives the app control of
your desktop.

Every sandboxed app is also told when the system goes to sleep or shuts down and
when the screen locks, so password managers such as Bitwarden can lock themselves.
An app may delay sleep for a few seconds to finish locking or saving. Apps can also
register a global menu on desktops that show one. These have no switch. An AppHub
template that turns the system bus off also turns off the sleep notices.

Folder selectors offer **Off**, **Read-only**, or **Read and write**. Use **Add
Folder…** at the bottom of **Folders** to add other folders, then choose their
access. **Home**, the first row, shares your whole home folder. Read and write
access to Home covers all other folders, so their rows are cleared and hidden, and
lets the app change files that run outside the sandbox. Grant it only to apps you
trust.
The Display selector lets you choose Wayland, X11, prefer Wayland with an X11
fallback, or neither. **Legacy** shares both and lets the app choose; apps set to
Standard by an older AppManager keep it. A small shield beside an app's icon
indicates sandboxing is enabled.

**App's Own Sandbox** decides whether an app may build a sandbox of its own inside
AppManager's. Browsers and other Chromium-based apps, such as Electron apps, use one
to keep web content away from the rest of the app. **Automatic** allows it for those
apps, **On** for any app, and **Off** never, in which case a Chromium-based app runs
with its own sandbox off. Allowing it lets the app create user namespaces, which
exposes more of the Linux kernel to it. Leave it on Automatic unless an app fails to
start or is known to switch its own sandbox off anyway. Changing the profile leaves
this choice as it is.

To let an app reach a desktop service no switch covers, use **Add Session Bus
Name** at the bottom of **Services** and type the service's exact bus name, such
as `org.gnome.Shell`. **See** lets the app find the name, **Talk** also lets it
send messages there, and **Own** also lets it take the name. A name ending in
`.*`, such as `org.mozilla.zen.*`, also covers the names below it. A wildcard over
a whole vendor, such as `org.kde.*`, a name a switch already covers or a repeated
name is marked and not saved. Talk gives
access to everything the service offers, so add only services the app needs.
Choosing Standard or Strict removes these names.

To enable sandboxing for new non-store apps or grant a folder to all sandboxed
apps, open **Preferences → Privacy & Security**. Global folder grants and folders
you added supplement every profile, including Strict.

## Always-shared appearance files

To keep apps looking like your desktop, these 19 hidden paths in your real home
folder (`~/`) are **always shared read-only when present**, in every sandbox
profile, including Strict. This access has no switch; it does not share all hidden
files or your whole home folder. An app's own permissions can make one of them
writable: Inkscape's Flathub permissions ask for `~/.config/gtk-3.0`, where GTK
keeps file chooser bookmarks.

```text
~/.config/gtk-3.0
~/.config/gtk-4.0
~/.config/dconf
~/.config/fontconfig
~/.config/Kvantum
~/.config/qt5ct
~/.config/qt6ct
~/.config/kdeglobals
~/.local/share/icons
~/.local/share/themes
~/.local/share/fonts
~/.local/share/color-schemes
~/.local/share/plasma/look-and-feel
~/.local/share/plasma/desktoptheme
~/.gtkrc-2.0
~/.themes
~/.icons
~/.fonts
~/.local/share/gnome-shell/extensions
```

## Apps installed from AppHub

When **Sandbox New Apps by Default** is on, downloads matching
[AppHub](https://xlc-dev.github.io/apphub/)'s catalog receive the store's per-app
sandbox template instead of Standard. The downloaded URL and SHA-256 must match
the catalog before that template is applied. For example, a music player can
receive read-only Music access, while an image editor can have network and sound
disabled. When the preference is off, AppHub downloads install unsandboxed like
any other app, unless you turn on **Sandboxed** in the installer. The template is
kept, so selecting **AppHub** later applies it.

Your changes, including turning sandboxing off, survive restarts and updates.
Existing installed-app settings take precedence when an app is first recognized
as an AppHub download; with the preference off, an unsandboxed app stays
unsandboxed. Selecting **AppHub** restores the saved template. After
uninstalling and reinstalling, only folders you added are restored;
the app otherwise receives its current template or normal installation defaults.

Failed catalog checks stop a web installation rather than silently choosing
broader permissions. A template requiring unsupported features, such as mounting
filesystems inside the sandbox, stops a sandboxed installation; with **Sandboxed**
off, the app installs unsandboxed. Catalog hashes check downloaded bytes; they are
not a guarantee that the app is safe.

## Permissions from Flathub

When Flathub also publishes an app, **Flathub** appears in its profile list.
Choosing it fetches the permissions Flathub lists for the app and shows them
before anything changes; **Apply** grants them as listed. AppManager finds the app
by the ID the AppImage declares, so it cannot confirm that the AppImage is the
same app as on Flathub. Review the list before applying.

Permissions that would let the app control your system or reach other apps' data,
such as `/tmp`, the Flatpak and GVfs services or desktop-wide settings, are never
applied; the review lists them under **Not Applied**. Session bus names no switch
covers become rows at the end of **Services**. Other access no switch covers, such
as folders, devices or system bus names, appears under **Additional Imported
Permissions**. Most entries can be removed one by one. Choosing Standard or Strict
replaces these permissions.

Flatpak apps open files through a desktop portal this sandbox does not provide, so
an imported app may need extra folder grants. If the AppImage declares no app ID,
or a different one than Flathub uses, set **App ID** in the app's **Advanced
Settings** so AppManager can find it. Enter only the app's real ID: a sandboxed
app may also take that name on the session bus, so a wrong ID lets it reach the
app that really uses it.

## Requirements

Sandboxing needs **bubblewrap** (`bwrap`), **xdg-dbus-proxy** and **fusermount3**
installed on your Linux system, plus working user namespaces and FUSE. The
AppManager AppImage bundles the squashfuse and dwarfs mount drivers. Bubblewrap
and the D-Bus proxy are supplied by your distribution.

If required tools are missing or sandbox setup fails, a sandboxed app refuses to
start rather than launching without confinement. Only **portable AppImage
installs** are supported; extracted apps cannot currently be sandboxed.

## Known issues and limitations

- **Private settings and accounts.** The app starts with a separate home folder
  beside the AppImage (`<app>.sandbox`), so it may ask you to configure accounts
  and settings again. File managers hide this folder while **Hide App Folders**
  is on in Preferences. Your old real-home configuration stays intact, and turning
  sandboxing off uses it again. Existing portable `.home`/`.config` data is moved
  into the sandbox when enabled and is not moved back when disabled.
- **Only AppManager's launchers are sandboxed.** The app runs sandboxed when you
  start it from the app menu, its desktop actions, its command in `~/.local/bin`
  or its autostart entry. Running the AppImage file itself, by double-clicking it
  in the Applications folder or from a terminal, starts it through its own
  AppImage runtime outside the sandbox, with your real home folder and settings.
- **Online accounts and mail.** Mail and calendar apps that use GNOME Online
  Accounts need the **Online Accounts** service. It also reaches Evolution Data
  Server, Contacts, Settings and passphrase prompts, so the app can access every
  configured account and its mail, calendar and contact data.
- **File access and links.** File dialogs show only visible folders. Dragging a
  file from outside may give the app a path it cannot open; grant its folder
  first. Web links open in your browser only for apps with network access. Map
  links (`maps:` and `geo:`) open the same way if you have a maps application.
  "Open containing folder" is not supported. Symlink targets need their own access
  if outside granted paths.
- **Remote folders.** Network permission alone does not enable desktop remote
  filesystem browsing, such as SMB or WebDAV through GVFS.
- **Sound includes microphone access.** Playback and recording cannot currently
  be granted separately.
- **Network is all-or-nothing.** With it enabled, an app can also reach services
  on localhost. There is no per-app firewall.
- **Display isolation varies.** X11 permits clients to observe other clients'
  input and windows. Prefer Wayland when the app supports it; additional Wayland
  isolation depends on your compositor.
- **Standard needs a display.** A terminal app on Standard does not start over SSH
  or on a text console. Set its Display to **Legacy** to run it there.
- **Security keys must be plugged in first.** The **Security Keys** switch shares
  FIDO2 and U2F keys only, not other USB or input devices. Keys are shared when
  the app starts, so plug the key in before starting the app.
- **Broad grants weaken isolation.** Full session bus, your whole home, or device
  access gives an app more reach. Game-controller access also exposes other input
  devices. Only grant what the app needs.
- **Your whole home still hides AppManager's folders.** An app with access to
  your whole home cannot see the applications folder (other apps, their private
  folders and AppManager itself), `~/.local/share/app-manager` (the app list and
  sandbox settings) or `~/.cache/app-manager` (other sandboxed apps' caches). Its
  own AppImage file is the exception: the app can read it, but not change it. It
  can still change files that run outside the sandbox, such as your shell startup
  files, so give write access to your whole home only to apps you trust.
- **Apps that start themselves again.** Every sandboxed app can read its own
  AppImage file and run it again, for example to open another window or to
  restart. The sandbox cannot mount an AppImage inside itself, so that second
  start has to unpack the app into the sandbox's temporary folder, which is kept
  in memory. AppImages built with uruntime do this by themselves. Others fail to
  start again unless the app asks for it with `--appimage-extract-and-run`. The
  file is read-only, so an app's built-in updater cannot replace it. Update the
  app with AppManager.
- **Location uses AppManager's switch.** Your desktop may not prompt or list the
  app separately because requests pass through AppManager's proxy. Use its
  Location switch to control that app; the desktop's global switch still applies.
- **Browser extension pairing.** Apps that pair with a browser extension, such as
  Bitwarden's browser unlock, register in the browser's native-messaging folder,
  which the separate home folder hides. Grant `~/.mozilla/native-messaging-hosts`
  (Firefox) or `~/.config/<browser>/NativeMessagingHosts` (Chromium-based) with
  **Read and write** under **Folders**, then restart the app and the browser.
  Press Ctrl+H in the folder picker to show hidden folders. This lets the app
  install a helper that your browser runs outside the sandbox. Apps that keep
  their connection socket elsewhere may still fail.
- **Suspend protection covers sandboxed apps only.** A running AppImage can stop
  the computer from suspending when the suspend catches it reading from its
  mounted image. AppManager prevents this for sandboxed apps: it pauses the app
  just before the suspend and resumes it afterwards. This needs systemd and
  logind; without them the app still runs, unprotected. Apps that are not
  sandboxed start through their own AppImage runtime and are not protected.
- **No containers or toolbox inside the sandbox.** A terminal in a sandboxed app,
  such as VS Code's, cannot run `toolbox` or `podman`. Both need to mount file
  systems and join namespaces, which the sandbox blocks so an app cannot undo its own
  restrictions, also when App's Own Sandbox is on. On Fedora, `toolbox` even reports "command not found", because
  its loader path under `/run/host` does not exist inside. Use a host terminal for
  these tools, or turn sandboxing off for development apps that depend on them.
- **Some apps need compatibility adjustments.** WebKitGTK apps run with their
  internal sandbox disabled because it conflicts with this one, and so do
  Chromium-based apps when App's Own Sandbox is Off or the system does not allow
  nested user namespaces; AppManager's outer sandbox remains active. Custom themes
  importing files from other folders may need an extra folder grant. Some apps
  can still fail with restricted permissions.

[Back to AppManager](../README.md)
