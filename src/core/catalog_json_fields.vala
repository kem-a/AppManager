namespace AppManager.Core {
    public class CatalogJson : Object {
        public static string str(Json.Object? obj, string key) {
            if (obj == null || !obj.has_member(key)) {
                return "";
            }
            var node = obj.get_member(key);
            if (node == null || node.is_null()) {
                return "";
            }
            if (node.get_node_type() != Json.NodeType.VALUE) {
                return "";
            }
            var type = node.get_value_type();
            if (type == typeof(string)) {
                return node.get_string() ?? "";
            }
            if (type == typeof(int64)) {
                return node.get_int().to_string();
            }
            if (type == typeof(double)) {
                var whole = (int64) node.get_double();
                if ((double) whole == node.get_double()) {
                    return whole.to_string();
                }
                return node.get_double().to_string();
            }
            if (type == typeof(bool)) {
                return node.get_boolean() ? "true" : "false";
            }
            return "";
        }

        public static int64 integer(Json.Object? obj, string key) {
            if (obj == null || !obj.has_member(key)) {
                return 0;
            }
            var node = obj.get_member(key);
            if (node == null || node.is_null() || node.get_node_type() != Json.NodeType.VALUE) {
                return 0;
            }
            var type = node.get_value_type();
            if (type == typeof(int64)) {
                return node.get_int();
            }
            if (type == typeof(double)) {
                return (int64) node.get_double();
            }
            if (type == typeof(string)) {
                int64 parsed;
                if (int64.try_parse((node.get_string() ?? "").strip(), out parsed)) {
                    return parsed;
                }
            }
            return 0;
        }

        public static Json.Object? obj(Json.Object? parent, string key) {
            if (parent == null || !parent.has_member(key)) {
                return null;
            }
            var node = parent.get_member(key);
            if (node == null || node.get_node_type() != Json.NodeType.OBJECT) {
                return null;
            }
            return node.get_object();
        }

        public static Json.Array? array(Json.Object? parent, string key) {
            if (parent == null || !parent.has_member(key)) {
                return null;
            }
            var node = parent.get_member(key);
            if (node == null || node.get_node_type() != Json.NodeType.ARRAY) {
                return null;
            }
            return node.get_array();
        }

        public static string string_list(Json.Object? parent, string key) {
            var items = array(parent, key);
            if (items == null) {
                return str(parent, key);
            }
            string[] parts = {};
            items.foreach_element((arr, index, node) => {
                if (node.get_node_type() == Json.NodeType.VALUE && node.get_value_type() == typeof(string)) {
                    var value = (node.get_string() ?? "").strip();
                    if (value != "") {
                        parts += value;
                    }
                }
            });
            return string.joinv(", ", parts);
        }

        public static bool string_list_contains(Json.Object? parent, string key, string expected) {
            var items = array(parent, key);
            if (items == null) {
                return str(parent, key) == expected;
            }
            bool found = false;
            items.foreach_element((arr, index, node) => {
                if (found) {
                    return;
                }
                if (node.get_node_type() == Json.NodeType.VALUE && node.get_value_type() == typeof(string)) {
                    if ((node.get_string() ?? "") == expected) {
                        found = true;
                    }
                }
            });
            return found;
        }

        public static string collect_text(Json.Node? node) {
            if (node == null || node.is_null()) {
                return "";
            }
            var builder = new StringBuilder();
            append_text(node, builder);
            return CatalogText.collapse_space(builder.str);
        }

        private static void append_text(Json.Node node, StringBuilder builder) {
            if (node.is_null()) {
                return;
            }
            switch (node.get_node_type()) {
            case Json.NodeType.VALUE:
                if (node.get_value_type() == typeof(string)) {
                    var value = (node.get_string() ?? "").strip();
                    if (value != "") {
                        if (builder.len > 0) {
                            builder.append_c(' ');
                        }
                        builder.append(value);
                    }
                }
                break;
            case Json.NodeType.ARRAY:
                node.get_array().foreach_element((arr, index, child) => {
                    append_text(child, builder);
                });
                break;
            case Json.NodeType.OBJECT:
                var object = node.get_object();
                if (object.has_member("value")) {
                    append_text(object.get_member("value"), builder);
                }
                object.foreach_member((parent, name, child) => {
                    if (name == "value") {
                        return;
                    }
                    var child_type = child.get_node_type();
                    if (child_type == Json.NodeType.ARRAY || child_type == Json.NodeType.OBJECT) {
                        append_text(child, builder);
                    }
                });
                break;
            default:
                break;
            }
        }
    }
}
