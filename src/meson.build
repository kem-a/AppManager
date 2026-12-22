app_ui_sources = files(
  'application.vala',
  'windows/dialog_window.vala',
  'windows/main_window.vala',
  'windows/preferences_window.vala',
  'windows/drop_window.vala',
  'windows/update_url_row.vala',
  'windows/url_install_dialog.vala',
  'windows/app_image_info_window.vala',
  'windows/details_window.vala',
  'windows/apphub_submission_page.vala',
  'utils/ui_utils.vala',
  'utils/kwin_frames.vala',
  'utils/update_indicator.vala',
  'utils/animated_app_view.vala'
)

app_sources = files('main.vala') + app_ui_sources

app_resources = gnome.compile_resources('app-manager-resources',
  join_paths(meson.project_source_root(), 'data', 'resources', 'app-manager.gresource.xml'),
  source_dir: join_paths(meson.project_source_root(), 'data', 'resources'),
  c_name: 'app_manager'
)

app_executable = executable('app-manager',
  core_sources + app_sources + app_resources,
  dependencies: [adw_dep, gtk_dep, gio_dep, gio_unix_dep, glib_dep, gmodule_dep, json_glib_dep, gee_dep, libsoup_dep, libsecret_dep],
  link_with: [crypto_shim_lib, seccomp_filter_lib, wayland_sc_lib, kwin_decoration_lib],
  include_directories: [crypto_shim_inc, kwin_decoration_inc],
  vala_args: ['--pkg', 'kwin-decoration'],
  install: true
)
