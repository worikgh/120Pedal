/* Minimal scan of the installed LV2 plugins with lilv and write the result
 * as JSON to the file named by the environment variable QZN3T_CATALOGUE_OUT
 * (or to stdout when unset).
 *
 * Output: one JSON document:
 *   {"plugins": [{"uri", "name", "author", "class", "category",
 *                 "audio_in", "audio_out", "midi_in", "midi_out",
 *                 "thumbnail", "ports": [{"symbol", "name", "min", "max",
 *                 "default", "integer", "toggled", "logarithmic", "units"}]}]}
 * Errors go to stderr and the exit status is non-zero.
 *
 * Built and run by the GUI in a worker thread (so a hung plugin scan never
 * blocks the touch screen).  Shared with the `lv2-sets` CLI by compiling the
 * same file.
 */
#include <lilv/lilv.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static FILE *g_out = NULL;

static void print_json_string(FILE *f, const char *s) {
    fputc('"', f);
    if (s) {
        for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
            switch (*p) {
                case '"': fputs("\\\"", f); break;
                case '\\': fputs("\\\\", f); break;
                case '\n': fputs("\\n", f); break;
                case '\r': fputs("\\r", f); break;
                case '\t': fputs("\\t", f); break;
                default:
                    if (*p < 0x20) fprintf(f, "\\u%04x", *p);
                    else fputc(*p, f);
            }
        }
    }
    fputc('"', f);
}

static void print_number(FILE *f, double v) {
    if (!isfinite(v)) v = 0.0;
    fprintf(f, "%.9g", v);
}

static char *node_string(const LilvNode *n) {
    if (!n) return NULL;
    const char *s = lilv_node_as_string(n);
    return s ? strdup(s) : NULL;
}

static int file_exists(const char *path) {
    if (!path) return 0;
    FILE *f = fopen(path, "r");
    if (!f) return 0;
    fclose(f);
    return 1;
}

/* Thumbnail: <plugin>.png next to the bundle (as mod-ui does), otherwise
 * screenshot.png / thumbnail.png in the bundle directory. */
static char *find_thumbnail(const LilvPlugin *plugin) {
    const char *bundle = lilv_node_as_uri(lilv_plugin_get_bundle_uri(plugin));
    const char *puri = lilv_node_as_uri(lilv_plugin_get_uri(plugin));
    if (!bundle || !puri) return NULL;
    const char *path = bundle;
    if (strncmp(path, "file://", 7) == 0) path += 7;
    size_t plen = strlen(path);
    while (plen > 0 && path[plen - 1] == '/') plen--;
    char *dir = malloc(plen + 1);
    if (!dir) return NULL;
    memcpy(dir, path, plen);
    dir[plen] = '\0';
    const char *file = strrchr(puri, '/');
    const char *end = file ? file : puri + strlen(puri);
    const char *start = end;
    while (start > puri && *(start - 1) != '/') start--;
    char *name = malloc((size_t)(end - start) + 1);
    char *result = NULL;
    if (name) {
        memcpy(name, start, (size_t)(end - start));
        name[end - start] = '\0';
        char *cand = malloc(strlen(dir) + strlen(name) + 16);
        if (cand) {
            sprintf(cand, "%s/%s.png", dir, name);
            if (file_exists(cand)) result = strdup(cand);
            size_t nl = strlen(name);
            if (!result && nl > 4 && strcmp(name + nl - 4, ".lv2") == 0) {
                name[nl - 4] = '\0';
                sprintf(cand, "%s/%s.png", dir, name);
                if (file_exists(cand)) result = strdup(cand);
            }
            free(cand);
        }
        free(name);
    }
    if (!result) {
        const char *candidates[] = {"screenshot.png", "thumbnail.png"};
        for (int i = 0; i < 2 && !result; i++) {
            char *cand = malloc(strlen(dir) + 32);
            if (!cand) break;
            sprintf(cand, "%s/%s", dir, candidates[i]);
            if (file_exists(cand)) result = strdup(cand);
            free(cand);
        }
    }
    free(dir);
    return result;
}

static const char *category_from_class(const LilvPluginClass *cls) {
    const LilvNode *uri_node = cls ? lilv_plugin_class_get_uri(cls) : NULL;
    const char *uri = (uri_node && lilv_node_is_uri(uri_node)) ? lilv_node_as_uri(uri_node) : "";
    const char *name = strrchr(uri, '#');
    name = name ? name + 1 : uri;
    if (strstr(name, "Distortion") || strstr(name, "Dist")) return "Distortion";
    if (strstr(name, "Delay")) return "Delay";
    if (strstr(name, "Reverb") || strstr(name, "Room")) return "Reverb";
    if (strstr(name, "Chorus") || strstr(name, "Flanger") || strstr(name, "Phaser") ||
        strstr(name, "Modulation") || strstr(name, "Tremolo") || strstr(name, "Vibrato"))
        return "Modulation";
    if (strstr(name, "Filter")) return "Filter";
    if (strstr(name, "Dynamics") || strstr(name, "Compressor")) return "Dynamics";
    if (strstr(name, "Amp")) return "Amp";
    if (strstr(name, "EQ") || strstr(name, "Equaliser")) return "EQ";
    return "Other";
}

/* One lv2:scalePoint (enumeration option): the value and its label */
typedef struct {
    double value;
    char *label;
} scale_point_t;

static int compare_scale_points(const void *a, const void *b) {
    const scale_point_t *sa = (const scale_point_t *)a;
    const scale_point_t *sb = (const scale_point_t *)b;
    if (sa->value < sb->value) return -1;
    if (sa->value > sb->value) return 1;
    return 0;
}

/* Print the scale points of a port, sorted by value:
 *   "scalePoints":[{"value":0,"label":"12ax7"},...]   ([] when none)
 * The labels are the names the web front end (mod-ui) shows for the
 * enumeration options (gx_amp's Model / Tonestack Model / Cab Model). */
static void print_scale_points(FILE *f, const LilvPlugin *plugin, const LilvPort *port) {
    fputs("\"scalePoints\":[", f);
    LilvScalePoints *points = lilv_port_get_scale_points(plugin, port);
    if (points) {
        const uint32_t n = lilv_scale_points_size(points);
        scale_point_t *arr = n ? calloc(n, sizeof(scale_point_t)) : NULL;
        uint32_t count = 0;
        if (arr) {
            LILV_FOREACH(scale_points, it, points) {
                const LilvScalePoint *pt = lilv_scale_points_get(points, it);
                const LilvNode *vnode = lilv_scale_point_get_value(pt);
                const LilvNode *lnode = lilv_scale_point_get_label(pt);
                if (!vnode || !lnode) continue;
                double v = (lilv_node_is_float(vnode) || lilv_node_is_int(vnode))
                               ? lilv_node_as_float(vnode)
                               : 0.0;
                arr[count].value = v;
                arr[count].label = node_string(lnode);
                count++;
            }
            qsort(arr, count, sizeof(scale_point_t), compare_scale_points);
            for (uint32_t i = 0; i < count; i++) {
                if (i) fputc(',', f);
                fputs("{\"value\":", f);
                print_number(f, arr[i].value);
                fputs(",\"label\":", f);
                print_json_string(f, arr[i].label ? arr[i].label : "");
                fputc('}', f);
                free(arr[i].label);
            }
            free(arr);
        }
        lilv_scale_points_free(points);
    }
    fputc(']', f);
}

static void print_ports(const LilvPlugin *plugin, const LilvNode *lv2_ControlPort,
                        const LilvNode *lv2_InputPort, const LilvNode *lv2_OutputPort,
                        const LilvNode *lv2_toggled, const LilvNode *lv2_integer,
                        const LilvNode *lv2_logarithmic, const LilvNode *lv2_unit) {
    FILE *f = g_out;
    fputs("\"ports\":[", f);
    int first = 1;
    for (uint32_t i = 0; i < lilv_plugin_get_num_ports(plugin); i++) {
        const LilvPort *port = lilv_plugin_get_port_by_index(plugin, i);
        if (!lilv_port_is_a(plugin, port, lv2_ControlPort)) continue;
        if (!lilv_port_is_a(plugin, port, lv2_InputPort)) continue;
        if (lilv_port_is_a(plugin, port, lv2_OutputPort)) continue;
        if (!first) fputc(',', f);
        first = 0;
        char *symbol = node_string(lilv_port_get_symbol(plugin, port));
        char *name = node_string(lilv_port_get_name(plugin, port));
        LilvNode *def = NULL, *mn = NULL, *mx = NULL;
        lilv_port_get_range(plugin, port, &def, &mn, &mx);
        /* min/max/default can be integer literals (lv2:integer ports such as
         * gx_amp's `model` 0..18), not only float literals; lilv_node_as_float
         * accepts both (see lilv.h) while lilv_node_is_float is false for an
         * int.  Accepting ints too keeps the real range: the old code fell
         * back to max 1 and the UI showed a 0/1 stepper instead of the
         * enumeration. */
        double dv = (def && (lilv_node_is_float(def) || lilv_node_is_int(def))) ? lilv_node_as_float(def) : 0.0;
        double minv = (mn && (lilv_node_is_float(mn) || lilv_node_is_int(mn))) ? lilv_node_as_float(mn) : 0.0;
        double maxv = (mx && (lilv_node_is_float(mx) || lilv_node_is_int(mx))) ? lilv_node_as_float(mx) : 1.0;
        if (maxv <= minv) maxv = minv + 1.0;
        if (dv < minv) dv = minv;
        if (dv > maxv) dv = maxv;
        LilvNode *units = lilv_port_get(plugin, port, lv2_unit);
        char *units_s = units ? strdup(lilv_node_as_string(units)) : NULL;
        fputs("{", f);
        fputs("\"symbol\":", f); print_json_string(f, symbol ? symbol : ""); fputc(',', f);
        fputs("\"name\":", f); print_json_string(f, name ? name : (symbol ? symbol : "")); fputc(',', f);
        fputs("\"min\":", f); print_number(f, minv); fputc(',', f);
        fputs("\"max\":", f); print_number(f, maxv); fputc(',', f);
        fputs("\"default\":", f); print_number(f, dv); fputc(',', f);
        fputs("\"integer\":", f); fputs(lilv_port_has_property(plugin, port, lv2_integer) ? "true" : "false", f); fputc(',', f);
        fputs("\"toggled\":", f); fputs(lilv_port_has_property(plugin, port, lv2_toggled) ? "true" : "false", f); fputc(',', f);
        fputs("\"logarithmic\":", f); fputs(lilv_port_has_property(plugin, port, lv2_logarithmic) ? "true" : "false", f); fputc(',', f);
        fputs("\"units\":", f); print_json_string(f, units_s ? units_s : ""); fputc(',', f);
        print_scale_points(f, plugin, port);
        fputc('}', f);
        if (def) lilv_node_free(def);
        if (mn) lilv_node_free(mn);
        if (mx) lilv_node_free(mx);
        if (units) lilv_node_free(units);
        free(units_s);
        free(symbol);
        free(name);
    }
    fputs("]", f);
}

int lv2_scan_catalogue(const char *output_file) {
    FILE *f = stdout;
    if (output_file && *output_file) {
        f = fopen(output_file, "w");
        if (!f) {
            fprintf(stderr, "lv2-catalogue: cannot write %s\n", output_file);
            return 1;
        }
    }
    g_out = f;
    LilvWorld *world = lilv_world_new();
    if (!world) {
        fprintf(stderr, "lv2-catalogue: cannot create the lilv world\n");
        if (f != stdout) fclose(f);
        return 1;
    }
    lilv_world_load_all(world);
    const LilvPlugins *plugins = lilv_world_get_all_plugins(world);

    LilvNode *lv2_AudioPort = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#AudioPort");
    LilvNode *lv2_ControlPort = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#ControlPort");
    LilvNode *lv2_InputPort = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#InputPort");
    LilvNode *lv2_OutputPort = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#OutputPort");
    LilvNode *atom_AtomPort = lilv_new_uri(world, "http://lv2plug.in/ns/ext/atom#AtomPort");
    LilvNode *midi_MidiEvent = lilv_new_uri(world, "http://lv2plug.in/ns/ext/midi#MidiEvent");
    LilvNode *lv2_toggled = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#toggled");
    LilvNode *lv2_integer = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#integer");
    LilvNode *lv2_logarithmic = lilv_new_uri(world, "http://lv2plug.in/ns/lv2core#logarithmic");
    LilvNode *lv2_unit = lilv_new_uri(world, "http://lv2plug.in/ns/ext/units#unit");

    fputs("{\"plugins\":[", f);
    int first = 1;
    LILV_FOREACH(plugins, it, plugins) {
        const LilvPlugin *plugin = lilv_plugins_get(plugins, it);
        const LilvNode *uri_node = lilv_plugin_get_uri(plugin);
        if (!uri_node || !lilv_node_is_uri(uri_node)) continue;
        const char *uri = lilv_node_as_uri(uri_node);
        char *name = node_string(lilv_plugin_get_name(plugin));
        char *author = NULL;
        LilvNode *author_node = lilv_plugin_get_author_name(plugin);
        if (author_node && lilv_node_is_string(author_node)) author = node_string(author_node);
        const char *category = category_from_class(lilv_plugin_get_class(plugin));

        int audio_in = 0, audio_out = 0, midi_in = 0, midi_out = 0;
        for (uint32_t i = 0; i < lilv_plugin_get_num_ports(plugin); i++) {
            const LilvPort *port = lilv_plugin_get_port_by_index(plugin, i);
            if (lilv_port_is_a(plugin, port, lv2_AudioPort)) {
                if (lilv_port_is_a(plugin, port, lv2_InputPort) && !lilv_port_is_a(plugin, port, lv2_OutputPort)) audio_in++;
                if (lilv_port_is_a(plugin, port, lv2_OutputPort)) audio_out++;
            } else if (lilv_port_is_a(plugin, port, atom_AtomPort) && lilv_port_supports_event(plugin, port, midi_MidiEvent)) {
                if (lilv_port_is_a(plugin, port, lv2_InputPort)) midi_in++;
                if (lilv_port_is_a(plugin, port, lv2_OutputPort)) midi_out++;
            }
        }
        char *thumbnail = find_thumbnail(plugin);

        if (!first) fputc(',', f);
        first = 0;
        fputs("{\"uri\":", f); print_json_string(f, uri);
        fputs(",\"name\":", f); print_json_string(f, name ? name : uri);
        fputs(",\"author\":", f); print_json_string(f, author ? author : "");
        fputs(",\"class\":", f); print_json_string(f, category);
        fputs(",\"category\":", f); print_json_string(f, category);
        fprintf(f, ",\"audio_in\":%d,\"audio_out\":%d,\"midi_in\":%d,\"midi_out\":%d", audio_in, audio_out, midi_in, midi_out);
        fputs(",\"thumbnail\":", f); print_json_string(f, thumbnail ? thumbnail : "");
        fputc(',', f);
        print_ports(plugin, lv2_ControlPort, lv2_InputPort, lv2_OutputPort,
                    lv2_toggled, lv2_integer, lv2_logarithmic, lv2_unit);
        fputc('}', f);
        free(name);
        free(author);
        free(thumbnail);
    }
    fputs("]}\n", f);

    lilv_node_free(lv2_AudioPort);
    lilv_node_free(lv2_ControlPort);
    lilv_node_free(lv2_InputPort);
    lilv_node_free(lv2_OutputPort);
    lilv_node_free(atom_AtomPort);
    lilv_node_free(midi_MidiEvent);
    lilv_node_free(lv2_toggled);
    lilv_node_free(lv2_integer);
    lilv_node_free(lv2_logarithmic);
    lilv_node_free(lv2_unit);
    lilv_world_free(world);
    if (f != stdout) {
        if (fclose(f) != 0) {
            fprintf(stderr, "lv2-catalogue: error writing %s\n", output_file);
            return 1;
        }
    } else {
        fflush(stdout);
    }
    return 0;
}

#ifndef LV2_SHIM_NO_MAIN
int main(int argc, char **argv) {
    const char *out = argc > 1 ? argv[1] : getenv("QZN3T_CATALOGUE_OUT");
    return lv2_scan_catalogue(out);
}
#endif
