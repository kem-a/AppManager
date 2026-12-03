/*
 * Vala bindings for the KWin decoration helper (src/utils/kwin_decoration.c).
 * The KDE server-decoration protocol needs generated C, so the helper does the
 * talking.
 */
[CCode (cheader_filename = "kwin_decoration.h")]
namespace AppManager.KwinDecoration {
    [CCode (cname = "AmKwinDecorationModeFunc", has_target = false)]
    public delegate void ModeFunc (Gtk.Window window, bool kwin_draws);

    [CCode (cname = "am_kwin_decoration_init")]
    public bool init (Gdk.Display display, ModeFunc func);

    [CCode (cname = "am_kwin_decoration_request")]
    public void request (Gtk.Window window);
}
