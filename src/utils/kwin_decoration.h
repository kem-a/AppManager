#ifndef AM_KWIN_DECORATION_H
#define AM_KWIN_DECORATION_H

#include <gtk/gtk.h>

/* Called with KWin's answer for a window: TRUE while KWin draws its frame. */
typedef void (*AmKwinDecorationModeFunc) (GtkWindow *window, gboolean kwin_draws);

/**
 * Binds KWin's server-decoration manager on display. FALSE when the display is
 * not Wayland, the compositor does not offer the protocol or the helper was
 * built without Wayland. func receives every mode KWin sends.
 */
gboolean am_kwin_decoration_init (GdkDisplay *display, AmKwinDecorationModeFunc func);

/**
 * Asks KWin to frame a mapped window. Call on every map: a hidden window gets a
 * new xdg_toplevel. A window without an application (libadwaita's dialog
 * windows) also gets the application's id, for KWin's icon and rules.
 */
void am_kwin_decoration_request (GtkWindow *window);

#endif /* AM_KWIN_DECORATION_H */
