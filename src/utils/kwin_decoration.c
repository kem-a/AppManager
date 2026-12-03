/*
 * KWin title bars for libadwaita windows on Plasma (docs/kde-look.md, Phase 2).
 *
 * libadwaita windows are always client-decorated. GTK only creates a KDE
 * server-decoration object for windows that are not (GTK 4.24
 * gdk_wayland_toplevel_set_decorated), so it never creates one for their
 * surface and KWin leaves them unframed. This helper creates the object itself
 * and requests server mode. KWin answers with the mode it applies: it drops the
 * frame of maximized windows when BorderlessMaximizedWindows is set.
 */

#include "kwin_decoration.h"

#ifdef HAVE_KWIN_DECORATION

#include <string.h>
#include <gdk/wayland/gdkwayland.h>

#include "server-decoration-client-protocol.h"

#define DECORATION_KEY "am-kwin-decoration"

static struct org_kde_kwin_server_decoration_manager *manager;
static AmKwinDecorationModeFunc mode_func;

static void
handle_global (void *data, struct wl_registry *registry, uint32_t name,
               const char *interface, uint32_t version)
{
  (void) data;
  (void) version;
  if (manager == NULL &&
      strcmp (interface, org_kde_kwin_server_decoration_manager_interface.name) == 0)
    manager = wl_registry_bind (registry, name, &org_kde_kwin_server_decoration_manager_interface, 1);
}

static void
handle_global_remove (void *data, struct wl_registry *registry, uint32_t name)
{
  (void) data;
  (void) registry;
  (void) name;
}

static const struct wl_registry_listener registry_listener = {
  handle_global,
  handle_global_remove,
};

static void
handle_mode (void *data, struct org_kde_kwin_server_decoration *decoration, uint32_t mode)
{
  GtkNative *native = gtk_native_get_for_surface (GDK_SURFACE (data));

  (void) decoration;
  if (GTK_IS_WINDOW (native))
    mode_func (GTK_WINDOW (native), mode == ORG_KDE_KWIN_SERVER_DECORATION_MANAGER_MODE_SERVER);
}

static const struct org_kde_kwin_server_decoration_listener decoration_listener = {
  handle_mode,
};

gboolean
am_kwin_decoration_init (GdkDisplay *display, AmKwinDecorationModeFunc func)
{
  struct wl_display *wl_display;
  struct wl_display *wrapper;
  struct wl_event_queue *queue;
  struct wl_registry *registry;

  if (manager != NULL)
    return TRUE;
  if (!GDK_IS_WAYLAND_DISPLAY (display) ||
      !gdk_wayland_display_query_registry (display, org_kde_kwin_server_decoration_manager_interface.name))
    return FALSE;

  /* A private queue for the round trip, so GTK's events are not dispatched from here */
  wl_display = gdk_wayland_display_get_wl_display (display);
  queue = wl_display_create_queue (wl_display);
  wrapper = wl_proxy_create_wrapper (wl_display);
  wl_proxy_set_queue ((struct wl_proxy *) wrapper, queue);
  registry = wl_display_get_registry (wrapper);
  wl_proxy_wrapper_destroy (wrapper);
  wl_registry_add_listener (registry, &registry_listener, NULL);
  wl_display_roundtrip_queue (wl_display, queue);
  wl_registry_destroy (registry);

  /* GTK dispatches the default queue, so KWin's answers arrive on the main loop */
  if (manager != NULL)
    wl_proxy_set_queue ((struct wl_proxy *) manager, NULL);
  wl_event_queue_destroy (queue);

  mode_func = func;
  return manager != NULL;
}

void
am_kwin_decoration_request (GtkWindow *window)
{
  GdkSurface *surface;
  struct org_kde_kwin_server_decoration *decoration;
  GApplication *app;

  if (manager == NULL)
    return;
  surface = gtk_native_get_surface (GTK_NATIVE (window));
  if (!GDK_IS_WAYLAND_TOPLEVEL (surface))
    return;

  decoration = g_object_get_data (G_OBJECT (surface), DECORATION_KEY);
  if (decoration == NULL)
    {
      decoration = org_kde_kwin_server_decoration_manager_create (manager,
                                                                  gdk_wayland_surface_get_wl_surface (surface));
      org_kde_kwin_server_decoration_add_listener (decoration, &decoration_listener, surface);
      g_object_set_data_full (G_OBJECT (surface), DECORATION_KEY, decoration,
                              (GDestroyNotify) org_kde_kwin_server_decoration_release);
    }
  org_kde_kwin_server_decoration_request_mode (decoration, ORG_KDE_KWIN_SERVER_DECORATION_MANAGER_MODE_SERVER);

  app = g_application_get_default ();
  if (gtk_window_get_application (window) == NULL && app != NULL &&
      g_application_get_application_id (app) != NULL)
    gdk_wayland_toplevel_set_application_id (GDK_TOPLEVEL (surface), g_application_get_application_id (app));
}

#else

gboolean
am_kwin_decoration_init (GdkDisplay *display, AmKwinDecorationModeFunc func)
{
  (void) display;
  (void) func;
  return FALSE;
}

void
am_kwin_decoration_request (GtkWindow *window)
{
  (void) window;
}

#endif
