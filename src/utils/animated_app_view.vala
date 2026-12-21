namespace AppManager.Utils {
    /** Animates stable app identities across rebuilds of a grid or list. */
    public class AnimatedAppView : Gtk.Widget {
        public Gtk.Widget items { get; private set; }
        // Widgets whose children are animated. Positions are compared in
        // items, so rows can slide between nested lists (list view groups).
        private Gtk.Widget[] containers;

        private class Position : Object {
            public float x;
            public float y;

            public Position(float x, float y) {
                this.x = x;
                this.y = y;
            }
        }

        private Gee.HashMap<string, Position> previous_positions = new Gee.HashMap<string, Position>();
        private Gee.HashMap<string, Position> offsets = new Gee.HashMap<string, Position>();
        private Adw.TimedAnimation animation;
        private double progress = 1;
        private bool reorder_pending = false;
        // Untransformed positions and width of the last allocation, for reflows.
        private Gee.HashMap<string, Position> natural_positions = new Gee.HashMap<string, Position>();
        private int last_width = 0;

        /** Also slide the cells a width change moves to another row or column. */
        public bool animate_reflow { get; set; default = false; }

        public AnimatedAppView(Gtk.Widget items, Gtk.Widget[]? containers = null) {
            this.items = items;
            this.containers = containers != null ? containers : new Gtk.Widget[] { items };
            items.set_parent(this);
            weak AnimatedAppView view = this;
            var target = new Adw.CallbackAnimationTarget((value) => {
                view.progress = value;
                view.queue_allocate();
            });
            animation = new Adw.TimedAnimation(this, 0, 1, 500, target);
            animation.easing = Adw.Easing.EASE_OUT_CUBIC;
            animation.done.connect(() => {
                view.offsets.clear();
                view.queue_allocate();
            });
        }

        /** Call before replacing children; identities must survive app updates. */
        public void begin_reorder(bool enabled) {
            if (!enabled) {
                animation.reset();
                previous_positions.clear();
                offsets.clear();
                reorder_pending = false;
                queue_allocate();
                return;
            }
            // Several refreshes can arrive before the next allocation. Keep the
            // last visible positions rather than sampling unallocated new cells.
            if (reorder_pending) {
                return;
            }

            previous_positions.clear();
            if (get_mapped() && Adw.get_enable_animations(this)) {
                foreach (var child in tracked_children()) {
                    var id = child.get_data<string>("app-id");
                    var bounds = Graphene.Rect();
                    if (id == null || !child.compute_bounds(items, out bounds)) {
                        continue;
                    }
                    previous_positions.set(id, new Position(bounds.origin.x, bounds.origin.y));
                }
            }

            animation.reset();
            offsets.clear();
            reorder_pending = !previous_positions.is_empty;
        }

        private Gee.ArrayList<Gtk.Widget> tracked_children() {
            var children = new Gee.ArrayList<Gtk.Widget>();
            foreach (var container in containers) {
                for (var child = container.get_first_child(); child != null; child = child.get_next_sibling()) {
                    children.add(child);
                }
            }
            return children;
        }

        private Gee.HashMap<string, Position> child_positions() {
            var positions = new Gee.HashMap<string, Position>();
            foreach (var child in tracked_children()) {
                var id = child.get_data<string>("app-id");
                var bounds = Graphene.Rect();
                if (id != null && child.compute_bounds(items, out bounds)) {
                    positions.set(id, new Position(bounds.origin.x, bounds.origin.y));
                }
            }
            return positions;
        }

        // A width change shifts a cell by at most that much. A row change or a
        // larger jump means the cells reflowed.
        private bool reflowed(Gee.HashMap<string, Position> positions, int width_change) {
            foreach (var entry in positions.entries) {
                var last = natural_positions.get(entry.key);
                if (last != null && ((entry.value.y - last.y).abs() > 0.5f ||
                        (entry.value.x - last.x).abs() > width_change.abs() + 2)) {
                    return true;
                }
            }
            return false;
        }

        public override Gtk.SizeRequestMode get_request_mode() {
            return items.get_request_mode();
        }

        public override void measure(Gtk.Orientation orientation, int for_size,
                                     out int minimum, out int natural,
                                     out int minimum_baseline, out int natural_baseline) {
            items.measure(orientation, for_size, out minimum, out natural,
                out minimum_baseline, out natural_baseline);
        }

        public override void size_allocate(int width, int height, int baseline) {
            // Where the cells are drawn now, in case the new width reflows them.
            Gee.HashMap<string, Position>? drawn = null;
            if (animate_reflow && !reorder_pending && last_width > 0 && width != last_width) {
                drawn = child_positions();
            }

            // Restore the container's natural allocations before applying this
            // frame's transforms. Moving allocations also keeps pointer picking
            // and focus outlines aligned with the animated cells.
            foreach (var container in containers) {
                container.queue_allocate();
            }
            items.allocate(width, height, baseline, null);

            if (!Adw.get_enable_animations(this)) {
                animation.skip();
                previous_positions.clear();
                offsets.clear();
                reorder_pending = false;
                natural_positions.clear();
                last_width = 0;
                return;
            }

            bool start_animation = reorder_pending;
            reorder_pending = false;
            if (animate_reflow) {
                var natural = child_positions();
                if (drawn != null && reflowed(natural, width - last_width)) {
                    // Restart from the drawn positions, so a reflow during a
                    // running animation continues without a jump.
                    previous_positions = drawn;
                    offsets.clear();
                    progress = 0;
                    start_animation = true;
                }
                natural_positions = natural;
                last_width = width;
            }
            foreach (var child in tracked_children()) {
                var id = child.get_data<string>("app-id");
                var bounds = Graphene.Rect();
                if (id == null || !child.compute_bounds(items, out bounds)) {
                    continue;
                }
                if (start_animation) {
                    var previous = previous_positions.get(id);
                    if (previous != null) {
                        float dx = previous.x - bounds.origin.x;
                        float dy = previous.y - bounds.origin.y;
                        if (dx.abs() > 0.5f || dy.abs() > 0.5f) {
                            offsets.set(id, new Position(dx, dy));
                        }
                    }
                }
                var offset = offsets.get(id);
                if (offset != null) {
                    float remaining = start_animation ? 1 : (float) (1 - progress);
                    // The transform is relative to the row's own list.
                    var local = Graphene.Rect();
                    child.compute_bounds(child.get_parent(), out local);
                    var transform = new Gsk.Transform().translate(Graphene.Point() {
                        x = local.origin.x + offset.x * remaining,
                        y = local.origin.y + offset.y * remaining
                    });
                    child.allocate((int) bounds.size.width, (int) bounds.size.height, -1, transform);
                }
            }
            previous_positions.clear();
            if (start_animation && !offsets.is_empty) {
                animation.play();
            }
        }

        public override void snapshot(Gtk.Snapshot snapshot) {
            snapshot_child(items, snapshot);
        }

        public override void unmap() {
            animation.skip();
            previous_positions.clear();
            offsets.clear();
            reorder_pending = false;
            // The next allocation after a map starts fresh, never slides.
            natural_positions.clear();
            last_width = 0;
            base.unmap();
        }

        protected override void dispose() {
            if (items != null && items.get_parent() == this) {
                items.unparent();
            }
            base.dispose();
        }
    }
}
