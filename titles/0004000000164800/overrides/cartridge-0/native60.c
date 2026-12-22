/* Sun and Moon USA: written by tools/pokemon_native60.py from titles/00040000001B5000/overrides/cartridge-0/native60.c, which is the one to edit. */
/* Native 60 fps at the game's own speed for the Gen 7 Pokemon games (gfl2 engine): Ultra Sun USA
 * cartridge rev0 (00040000001B5000), whose addresses these are. Ultra Moon (00040000001B5100) and
 * Sun and Moon have their own, in files tools/pokemon_native60.py writes from this one.
 *
 * What the game does: the application's loop body 0x328130 runs one
 * tick per call. GameSys::GameManager's process 0x401438 runs the update (the proc manager's main,
 * 0x40262c) and then the draw (0x400FA4), the body waits for the vsync (0x401710) and swaps
 * (0x400EF4). In 30 fps mode (GameManager +9 is 1) the wait is two refreshes long, so every
 * picture is shown twice. The world matrices the draw reads are worked out in the update by the
 * scene graph's traversals (gfl2 SceneGraphManager::TraverseModelFast), each node's from its
 * parent's and its own local translation, scale and rotation (0x32C630).
 *
 * What this does: each such tick is shown as two pictures of one refresh each.
 *
 *   refresh A:  update N  ->  every node's local transform halfway between ticks N-1 and N, and
 *               the frames of 2D layouts' animations half a step back; the update's traversals
 *               again, and the layouts set from their frames again  ->  draw  ->  wait one
 *               refresh, swap
 *   refresh B:  local transforms and frames of tick N, the same calls again  ->  draw  ->  wait, swap
 *
 * The update runs once a tick, so speed, timers, scripts and random numbers stay as they are.
 * What "halfway" is, plainly: the midpoint of each node's local translation and scale, and the
 * normalised midpoint of its rotation quaternion. That is interpolation of the scene's local
 * transforms (skeleton joints included), done in the game's state before the game's own code
 * builds its matrices; it is not a half step of the animations. A layout's animations are a
 * half step: the frame the tick shows less half the slot's speed, set into the layout's panes by
 * the layout's own code, for slots that stepped by their speed since the tick before.
 *
 * Nothing goes on in C after a guest call (the host can stop inside the call and never come back
 * to the override): every call made from here returns to TRAMPOLINE, whose override reads a
 * record on the guest stack that says which step comes next. The host may also enter an
 * override twice for one call (it stops before the first instruction and comes back by the
 * address); every override here does the same thing the second time.
 *
 * GEN7_NATIVE60 in the environment is a mask of G7_* bits for testing, G7_DEFAULT without it.
 * GEN7_NATIVE60_LOG=<ticks> prints a line for each of the first ticks, to stderr (logcat on
 * Android, tag gen7native60, where stderr goes nowhere).
 */
#include <math.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "overrides.h"

/* ---- the game's functions and fields ------------------------------------------------------ */

/* the application's loop body, one tick a call: r0 the application, which holds the
   GameManager at APP_GAME_MANAGER. it returns 0 when the game is to end */
#define G7_LOOP 0x0031FF54u
#define G7_LOOP_ORIGINAL RECOMP_ORIGINAL(0x0031FF54)
#define APP_GAME_MANAGER 0x04u

/* GameSys::GameManager */
#define GM_FRAME_MODE_ASKED 0x08u  /* u8: a frame mode to change to, FRAME_MODE_NONE when none */
#define GM_FRAME_MODE 0x09u        /* u8: FRAME_MODE_60 or FRAME_MODE_30 */
#define GM_DRAW_OFF 0x4Cu          /* the process draws only while this is 0 */
#define FRAME_MODE_60 0u
#define FRAME_MODE_30 1u
#define FRAME_MODE_NONE 2u

/* the GameManager's draw, both screens: r0 the GameManager. the process calls it after the update */
#define G7_DRAW 0x003EEC94u
#define G7_DRAW_ORIGINAL RECOMP_ORIGINAL(0x003EEC94)
/* waits for the vsync, one refresh after the last swap in FRAME_MODE_60 and two in
   FRAME_MODE_30 (it reads GM_FRAME_MODE): r0 the GameManager */
#define G7_WAIT 0x003EF408u
#define G7_WAIT_ORIGINAL RECOMP_ORIGINAL(0x003EF408)
/* swaps the display buffers and notes the vsync count the next wait counts from: r0 the GameManager */
#define G7_SWAP 0x003EEBE4u

/* where the calls made from here return to: GameSys::GameProc::PreDrawFunc, which only returns.
   the override tells the game's own calls of it (from the vtables of procs that keep it) by the
   record on the stack, which only a return from here has */
#define TRAMPOLINE 0x003F3B28u

/* the scene graph's traversals, which work every node's world matrix out (gfl2
   renderingengine::scenegraph::SceneGraphManager): TraverseModelFast() the whole graph, no
   arguments; TraverseModelFast(DagNode *) and TraverseModelFastFromChild(DagNode *) a part, r0 the
   node. (TraverseModelFast(DagNode *) returns at once for a null r0 and runs on into 0x32BA3C.) */
#define G7_TRAVERSE_ALL 0x003235B8u
#define G7_TRAVERSE_ALL_ORIGINAL RECOMP_ORIGINAL(0x003235B8)
#define G7_TRAVERSE_NODE 0x00323510u
#define G7_TRAVERSE_NODE_ORIGINAL RECOMP_ORIGINAL(0x00323510)
#define G7_TRAVERSE_CHILD 0x003236FCu
#define G7_TRAVERSE_CHILD_ORIGINAL RECOMP_ORIGINAL(0x003236FC)

/* a traversal works one node out: r0 the traversal's visitor, r1 the node (a TransformNode). its
   world matrix (NODE_WORLD, 3x4) is the parent's times the matrix of its local transform, worked
   out again when the node is marked (NODE_FLAGS bit NODE_DIRTY) or its parent's changed */
#define G7_NODE_WORLD 0x00323EA8u
#define G7_NODE_WORLD_ORIGINAL RECOMP_ORIGINAL(0x00323EA8)
#define NODE_LOCAL 0x20u        /* translation (3 floats), scale (3), rotation quaternion x y z w (4) */
#define NODE_FLAGS 0x78u
#define NODE_DIRTY 1u
enum { LOCAL_TRANSLATION = 0, LOCAL_SCALE = 3, LOCAL_ROTATION = 6, LOCAL_FLOATS = 10 };

/* a camera's view matrix, worked out when asked for, in the update and in the draw
   (poke_3d::model::BaseCamera::GetViewMatrix): r0 the result, r1 the camera. it reads the camera's
   own place (CAMERA_PLACE: position, target, up, rotation quaternion x y z w, as SetupCameraLookAt
   0x41FD2C writes them) and the local transform of the node it follows (CAMERA_NODE; the field's
   camera keeps its own place still and moves that node), read as they are, without a traversal */
#define G7_CAMERA_VIEW 0x004A3818u
#define G7_CAMERA_VIEW_ORIGINAL RECOMP_ORIGINAL(0x004A3818)
#define CAMERA_PLACE 0x70u
#define CAMERA_NODE 0x08u
enum { CAMERA_POSITION = 0, CAMERA_TARGET = 3, CAMERA_UP = 6, CAMERA_ROTATION = 9, CAMERA_FLOATS = 13 };

/* a render path takes its camera (gfl2 SceneRenderPath::SetCamera): r0 the path. it copies the
   matrices of the camera the path's GetCamera gives (or, with none, the draw context's) to
   PATH_MATRICES in the object at PATH_DATA: a 4x4 projection, then a 3x4 view (rows, the
   translation last in each), and the draw uses that copy. the battle sets its paths so in the
   update, from matrices it works out itself (BaseCamera::GetViewMatrix is not asked) */
#define G7_PATH_SET_CAMERA 0x00336910u
#define G7_PATH_SET_CAMERA_ORIGINAL RECOMP_ORIGINAL(0x00336910)
#define PATH_DATA 0x04u
#define PATH_MATRICES 0x14Cu
enum { PATH_PROJECTION = 0, PATH_VIEW = 16, PATH_FLOATS = 28 };

/* a sequence demo's camera (DemoLib::Sequence::Player, SequencePlayer.cro, not named): r0 the
   player. in the update it steps the camera's animation and works out the camera's view
   (BaseCamera::GetViewMatrix, asked in the update only). the draw (SequencePlayer+0x8C58) copies
   the projection and view at DRAWING_PROJECTION and DRAWING_VIEW of the object at
   SEQUENCE_DRAWING into its pipeline's draw context, which the demo's paths take as their camera
   (the opening's island view after "Three months later"). Unknown: which code sets those
   two in the update. Sun and Moon: SequencePlayer+0xEC3C and +0x882C, the same code and offsets */
#define G7_SEQUENCE_CAMERA_ORIGINAL RECOMP_ORIGINAL_IN(SequencePlayer, 0x0000EC3C)
#define SEQUENCE_DRAWING 0xB8u
#define DRAWING_PROJECTION 0x70u
#define DRAWING_VIEW 0xF0u

/* a screen's fade (gfl2 FadeManager::Update calls each fade's Update through its vtable: r0 the
   fade). while it runs (FADE_STATE 2 out, 3 in) and FADE_STILL is clear, each tick adds FADE_STEP
   (r g b a floats) to FADE_COLOR and counts FADE_DONE up to FADE_TICKS (both set to 0 at the end, the
   colour then set to its target). a fade of FADE_TYPE 0 (a colour) then gives the colour, each byte
   the float truncated (vcvt.u32.f32), to the four vertex colours of a picture pane through
   app::util::G2DUtil::SetVtxColorElementOfPicturePane (G7_PANE_COLORS, PANE_COLORS_BYTES long),
   which finds the pane by name and calls its virtual nw::lyt::Picture::SetVtxColor
   (G7_PICTURE_COLOR: r0 the pane, r1 the corner, r2 the colour's address; it stores the colour at
   PICTURE_COLORS + 4 * corner). Unknown: FADE_TYPE 2 (a layout animation) sets the pane's
   alpha (SetPaneAlpha, no virtual call to learn the pane by) and stays at 30 */
#define G7_FADE_UPDATE 0x003C27ACu
#define G7_FADE_UPDATE_ORIGINAL RECOMP_ORIGINAL(0x003C27AC)
#define G7_PANE_COLORS 0x003115D4u
#define PANE_COLORS_BYTES 0xA4u
#define G7_PICTURE_COLOR 0x002A79A8u
#define G7_PICTURE_COLOR_ORIGINAL RECOMP_ORIGINAL(0x002A79A8)
#define FADE_TYPE 0x18u
#define FADE_STATE 0x1Cu
#define FADE_DONE 0x30u
#define FADE_TICKS 0x34u
#define FADE_COLOR 0x38u
#define FADE_STEP 0x48u
#define FADE_STILL 0x68u
#define PICTURE_COLORS 0xA8u
enum { FADE_TYPE_COLOR = 0, FADE_STATE_OUT = 2, FADE_STATE_IN = 3, FADE_COLOR_FLOATS = 4, PICTURE_CORNERS = 4 };

/* a 2D layout's work (gfl2::lyt::LytWk) is updated once a tick: r0 the LytWk. unless its core's
   LYTWK_CORE_STILL byte is set, the core's layout (an nw::lyt layout) sets its panes from the frames
   of its animations (the layout's vtable function LAYOUT_APPLY: r0 the layout, r1 that function's
   own address, as 0x35B724 passes it), and then each slot that steps moves its animation's frame
   on by its speed (0x35B748, looping or stopping at the end). so a tick's picture shows the frames
   from before the step. a slot steps when its four flag bytes are set and it has an animation */
#define G7_LAYOUT_UPDATE 0x00350CD8u
#define G7_LAYOUT_UPDATE_ORIGINAL RECOMP_ORIGINAL(0x00350CD8)
#define LYTWK_CORE 0x04u
#define LYTWK_CORE_STILL 0x05u
#define CORE_LAYOUT 0x10u
#define CORE_SLOTS 0xE4u
#define CORE_SLOT_COUNT 0xE8u
#define SLOT_BYTES 0x24u
#define SLOT_FLAG_BYTES 4u
#define SLOT_ANIMATION 0x08u
#define SLOT_SPEED 0x1Cu
#define ANIMATION_FRAME 0x10u
#define LAYOUT_APPLY 0x24u
/* two updates reach the LytWk's by a tail branch, which the override of it did not see (the X menu's
   cursor stayed at 30, run g7n60-menu-lyt2): app::tool::MenuCursor::Update, r0 the cursor with its
   LytWk at CURSOR_LYTWK, and NetAppLib::UI::NetAppMenuCursor::Update, which runs on into it with the
   cursor at NETAPP_CURSOR. Unknown: App::Tool::MapManager::Update (0x2CF64C) reaches it the
   same way after work of its own (0x2CF238), which may set frames first: not covered */
#define G7_MENU_CURSOR_UPDATE_ORIGINAL RECOMP_ORIGINAL(0x002E9CCC)
#define G7_NETAPP_CURSOR_UPDATE_ORIGINAL RECOMP_ORIGINAL(0x002E9CC4)
#define CURSOR_LYTWK 0x10u
#define NETAPP_CURSOR 0x08u

/* the console's clock, which the game's waits for a refresh go by: its ticks to a refresh (ORAS's
   native60.c measured the same console), and how much of a refresh the update with the halfway
   picture's draw, and the second draw, may each take. past that a pass would miss its refresh and
   the game would run late, so such a tick runs as the game has it: one picture, two refreshes */
#define REFRESH_TICKS 4481500u
#define REFRESH_ROOM 0.9f

/* ---- switches ------------------------------------------------------------------------------- */

enum {
    G7_ENABLED = 1u << 0,    /* two pictures of one refresh each for a tick of the 30 fps mode */
    G7_HALFWAY = 1u << 1,    /* the first of them with the scene's local transforms halfway */
    G7_TEST_SAME = 1u << 2,  /* self-test: the halfway picture is tick N itself, through all the same steps */
};
#define G7_DEFAULT (G7_ENABLED | G7_HALFWAY)

/* a node whose translation went further than this in a tick jumped (a warp, a cut, a new node at
   the place of an old one): it is shown where it is. Unknown: the field's units; 64 is a guess
   to be checked against the logged moves */
#define JUMP_UNITS 64.0f
/* the same for a camera's position or target: a cut. Unknown: checked against logged moves only */
#define CAMERA_JUMP_UNITS 256.0f
/* a path's view that turned further than this in a tick was cut, not turned: the cosine of half
   the angle (45 degrees). Unknown: a guess, checked against the battle's pictures only */
#define PATH_CUT_HALF_COS 0.9239f

#if __has_include(<dlfcn.h>)
#include <dlfcn.h>
#define G7_LOG_TAG "gen7native60"
#define ANDROID_LOG_INFO 4
#endif

/* a line of the log (liblog is looked up, not linked) */
static void g7_print(const char *format, ...) {
    char line[512];
    va_list args;
    va_start(args, format);
    vsnprintf(line, sizeof line, format, args);
    va_end(args);
#if __has_include(<dlfcn.h>)
    static int (*print)(int, const char *, const char *, ...);
    static int tried;
    if (!tried) {
        tried = 1;
        void *log = dlopen("liblog.so", RTLD_NOW);
        if (log) print = (int (*)(int, const char *, const char *, ...))dlsym(log, "__android_log_print");
    }
    if (print) {
        print(ANDROID_LOG_INFO, G7_LOG_TAG, "%s", line);
        return;
    }
#endif
    fprintf(stderr, "%s\n", line);
}

static uint32_t g7_flags(void) {
    static uint32_t flags = ~0u;
    if (flags == ~0u) {
        const char *value = getenv("GEN7_NATIVE60");
        flags = value && *value ? (uint32_t)strtoul(value, NULL, 0) : G7_DEFAULT;
        g7_print("gen7 native60: flags 0x%X", flags);
    }
    return flags;
}

static int g7_log_ticks(void) {
    static int ticks = -1;
    if (ticks < 0) {
        const char *value = getenv("GEN7_NATIVE60_LOG");
        ticks = value && *value ? atoi(value) : 0;
    }
    return ticks;
}

/* ---- what the update did, noted as it runs ------------------------------------------------- */

#define MAX_NODES 16384 /* a power of two */
#define MAX_TRAVERSALS 32

typedef struct {
    uint32_t node;
    uint8_t moved;
    float now[LOCAL_FLOATS];
    float before[LOCAL_FLOATS];
} Node;

/* a call the update made that a pass makes again: a traversal, or a layout setting its panes */
typedef struct { uint32_t function, r0, r1; } Call;

#define MAX_LAYOUTS 128
#define MAX_FRAMES 1024
/* an animation frame of a layout's slot that stepped this tick: the frame the picture shows, the
   slot's speed, the frame after the step (read when the update is over), and whether the tick
   before showed this frame less its speed then, so that halfway between the two pictures is the
   midpoint of the two frames shown. again: noted at the layout's second update in the tick, whose
   frames the picture shows (no halfway for them). at is 0 for a frame noted at the first of two */
typedef struct {
    uint32_t core, at;
    float shown, speed, stepped, midpoint;
    uint8_t halfway, again;
} Frame;

#define MAX_CAMERAS 16
/* a camera whose view was asked for lately: known by its address and the class (first word) it
   had then, so that memory a camera left is not taken for it */
typedef struct {
    uint32_t camera, class_word, seen_tick, noted_tick;
    uint8_t placed;
    uint32_t node, node_noted_tick;
    float now[CAMERA_FLOATS];
    float before[CAMERA_FLOATS];
    Node followed;
} Camera;

#define MAX_PATHS 16
/* a render path, or a sequence demo, that took its camera in the update: known like a camera by
   its address (path) and class; where its projection and view are, and them at the end
   of this tick's update and the tick before's */
typedef struct {
    uint32_t path, class_word, projection, view, seen_tick, noted_tick;
    uint8_t placed;
    float now[PATH_FLOATS];
    float before[PATH_FLOATS];
} Path;

#define MAX_FADES 4
/* a fade updated this tick, the pane it coloured this tick, and the pane's colours of tick N while
   refresh A shows the halfway colour */
typedef struct {
    uint32_t fade, seen_tick, pane, pane_tick;
    uint8_t placed;
    uint32_t shown[PICTURE_CORNERS];
} Fade;

enum { PHASE_NONE, PHASE_UPDATE, PHASE_REPLAY, PHASE_DRAW };

static struct {
    uint32_t tick;
    uint8_t phase;
    /* while the wait of a pass runs: one refresh, not two */
    uint8_t short_wait;
    /* the nodes the update worked out this tick and the tick before, found by address */
    Node tables[2][MAX_NODES];
    int current;
    int node_count, full;
    /* whether the halfway local transforms are in the nodes now */
    uint8_t placed;
    Call traversals[MAX_TRAVERSALS];
    int traversal_count;
    /* the calls that set the update's layouts' panes from their frames; the frames of their slots
       that stepped, this tick's and the tick before's; whether halfway frames were set this tick */
    Call layouts[MAX_LAYOUTS];
    int layout_count;
    Frame frames[2][MAX_FRAMES];
    int frame_counts[2];
    uint8_t frames_placed;
    Camera cameras[MAX_CAMERAS];
    Path paths[MAX_PATHS];
    Fade fades[MAX_FADES];
    /* the fade whose Update the update entered last: the picture pane coloured from within it is its */
    Fade *fade_updating;
    /* by the console's clock: when the tick began and when the work of a picture began (the calls
       made again and the draw), what that took the last time, and whether this tick runs as the
       game has it for want of time */
    uint64_t tick_began, update_cost, draw_began, draw_cost;
    uint8_t timing_draw, whole;
    /* for the log */
    int moved_count, jumped_count, cameras_placed, paths_placed, fades_placed, frames_halfway;
    float longest_move, longest_camera_move;
} g7;

static uint64_t g7_clock(const Context *ctx) { return ctx->tick_end - (uint64_t)(int64_t)ctx->budget; }

/* notes when the work of a picture begins (the calls made again, then the draw of the game manager),
   for its cost when the wait after it begins. the calls made again are counted with the draw, as
   they take time in the same refresh (counting them made no measured difference so far) */
static void g7_draw_begins(const Context *ctx) {
    g7.draw_began = g7_clock(ctx);
    g7.timing_draw = 1;
}

static uint32_t g7_slot(uint32_t node) { return (node >> 2) * 0x9E3779B1u >> (32 - 14); }

/* the node's entry in a table, or the free one where it goes */
static Node *g7_find(Node *table, uint32_t node) {
    uint32_t slot = g7_slot(node);
    for (int probe = 0; probe < MAX_NODES; probe++, slot = (slot + 1) & (MAX_NODES - 1))
        if (table[slot].node == node || table[slot].node == 0) return &table[slot];
    return NULL;
}

static void g7_read_local(Context *ctx, uint32_t node, float *local) {
    for (int i = 0; i < LOCAL_FLOATS; i++) {
        uint32_t bits = mem_read32(ctx, node + NODE_LOCAL + 4u * (uint32_t)i);
        memcpy(&local[i], &bits, 4);
    }
}

static void g7_write_local(Context *ctx, uint32_t node, const float *local) {
    for (int i = 0; i < LOCAL_FLOATS; i++) {
        uint32_t bits;
        memcpy(&bits, &local[i], 4);
        mem_write32(ctx, node + NODE_LOCAL + 4u * (uint32_t)i, bits);
    }
    mem_write32(ctx, node + NODE_FLAGS, mem_read32(ctx, node + NODE_FLAGS) | NODE_DIRTY);
}

/* the update works a node out: its local transform now, and the tick before's */
static void g7_node_seen(Context *ctx, uint32_t node) {
    Node *table = g7.tables[g7.current];
    Node *seen = g7_find(table, node);
    if (!seen) { g7.full = 1; return; }
    if (seen->node == 0) {
        if (g7.node_count >= MAX_NODES / 2) { g7.full = 1; return; } /* keeps the probes short */
        seen->node = node;
        g7.node_count++;
    }
    g7_read_local(ctx, node, seen->now);
    Node *before = g7_find(g7.tables[!g7.current], node);
    seen->moved = before && before->node == node && memcmp(before->now, seen->now, sizeof seen->now) != 0;
    if (seen->moved) memcpy(seen->before, before->now, sizeof seen->before);
}

static void g7_traversal_seen(uint32_t function, uint32_t r0) {
    if (g7.phase != PHASE_UPDATE) return;
    /* the host may enter an override twice for one call: once is enough */
    if (g7.traversal_count > 0 && g7.traversals[g7.traversal_count - 1].function == function
        && g7.traversals[g7.traversal_count - 1].r0 == r0)
        return;
    if (g7.traversal_count == MAX_TRAVERSALS) { g7.full = 1; return; }
    g7.traversals[g7.traversal_count++] = (Call){ function, r0, 0 };
}

RECOMP_OVERRIDE(0x00323EA8) {
    if (g7.phase == PHASE_UPDATE) g7_node_seen(ctx, ctx->r[1]);
    TAIL_CALL(G7_NODE_WORLD_ORIGINAL);
}

RECOMP_OVERRIDE(0x003235B8) {
    g7_traversal_seen(G7_TRAVERSE_ALL, 0);
    TAIL_CALL(G7_TRAVERSE_ALL_ORIGINAL);
}

RECOMP_OVERRIDE(0x00323510) {
    if (ctx->r[0] != 0) g7_traversal_seen(G7_TRAVERSE_NODE, ctx->r[0]);
    TAIL_CALL(G7_TRAVERSE_NODE_ORIGINAL);
}

RECOMP_OVERRIDE(0x003236FC) {
    g7_traversal_seen(G7_TRAVERSE_CHILD, ctx->r[0]);
    TAIL_CALL(G7_TRAVERSE_CHILD_ORIGINAL);
}

/* ---- the halfway state ------------------------------------------------------------------------ */

static void g7_between(const Node *node, float *local) {
    for (int i = LOCAL_TRANSLATION; i < LOCAL_ROTATION; i++) local[i] = 0.5f * (node->before[i] + node->now[i]);
    /* the shorter way round: q and -q are the same rotation */
    float dot = 0.0f;
    for (int i = LOCAL_ROTATION; i < LOCAL_FLOATS; i++) dot += node->before[i] * node->now[i];
    float sign = dot < 0.0f ? -1.0f : 1.0f, length = 0.0f;
    for (int i = LOCAL_ROTATION; i < LOCAL_FLOATS; i++) {
        local[i] = node->before[i] * sign + node->now[i];
        length += local[i] * local[i];
    }
    length = sqrtf(length);
    for (int i = LOCAL_ROTATION; i < LOCAL_FLOATS; i++) local[i] = length > 0.0f ? local[i] / length : node->now[i];
}

static float g7_move(const Node *node) {
    float sum = 0.0f;
    for (int i = LOCAL_TRANSLATION; i < LOCAL_SCALE; i++) sum += (node->now[i] - node->before[i]) * (node->now[i] - node->before[i]);
    return sqrtf(sum);
}

/* puts every node that moved halfway (or, back, where tick N has it); returns how many */
static int g7_place(Context *ctx, int back) {
    int placed = 0;
    Node *table = g7.tables[g7.current];
    for (int slot = 0; slot < MAX_NODES; slot++) {
        const Node *node = &table[slot];
        if (node->node == 0 || !node->moved) continue;
        float move = g7_move(node);
        if (!back) {
            if (move > g7.longest_move) g7.longest_move = move;
            if (move > JUMP_UNITS) { g7.jumped_count++; continue; }
        } else if (move > JUMP_UNITS) {
            continue;
        }
        float local[LOCAL_FLOATS];
        if (back || (g7_flags() & G7_TEST_SAME)) memcpy(local, node->now, sizeof local);
        else g7_between(node, local);
        g7_write_local(ctx, node->node, local);
        placed++;
    }
    return placed;
}

/* ---- cameras ------------------------------------------------------------------------------------ */

static void g7_read_floats(Context *ctx, uint32_t at, float *values, int count) {
    for (int i = 0; i < count; i++) {
        uint32_t bits = mem_read32(ctx, at + 4u * (uint32_t)i);
        memcpy(&values[i], &bits, 4);
    }
}

static void g7_write_floats(Context *ctx, uint32_t at, const float *values, int count) {
    for (int i = 0; i < count; i++) {
        uint32_t bits;
        memcpy(&bits, &values[i], 4);
        mem_write32(ctx, at + 4u * (uint32_t)i, bits);
    }
}

RECOMP_OVERRIDE(0x004A3818) {
    uint32_t camera = ctx->r[1];
    Camera *free_entry = NULL, *seen = NULL;
    for (int i = 0; i < MAX_CAMERAS; i++) {
        Camera *entry = &g7.cameras[i];
        if (entry->camera == camera) seen = entry;
        else if (!free_entry && (entry->camera == 0 || entry->seen_tick + 2 < g7.tick)) free_entry = entry;
    }
    uint32_t class_word = mem_read32(ctx, camera);
    if (seen && seen->class_word != class_word) { seen->camera = 0; seen = NULL; }
    if (!seen && free_entry) {
        memset(free_entry, 0, sizeof *free_entry);
        free_entry->camera = camera;
        free_entry->class_word = class_word;
        seen = free_entry;
    }
    if (seen) seen->seen_tick = g7.tick;
    TAIL_CALL(G7_CAMERA_VIEW_ORIGINAL);
}

/* the midpoint of a camera's place; 0 when it did not move or jumped */
static int g7_camera_between(Camera *entry, float *place) {
    float move = 0.0f, target_move = 0.0f;
    for (int i = 0; i < 3; i++) {
        move += (entry->now[CAMERA_POSITION + i] - entry->before[CAMERA_POSITION + i]) * (entry->now[CAMERA_POSITION + i] - entry->before[CAMERA_POSITION + i]);
        target_move += (entry->now[CAMERA_TARGET + i] - entry->before[CAMERA_TARGET + i]) * (entry->now[CAMERA_TARGET + i] - entry->before[CAMERA_TARGET + i]);
    }
    move = sqrtf(move > target_move ? move : target_move);
    if (move > g7.longest_camera_move) g7.longest_camera_move = move;
    if (move > CAMERA_JUMP_UNITS || memcmp(entry->now, entry->before, sizeof entry->now) == 0) return 0;
    for (int i = 0; i < CAMERA_ROTATION; i++) place[i] = 0.5f * (entry->before[i] + entry->now[i]);
    float dot = 0.0f, length = 0.0f;
    for (int i = CAMERA_ROTATION; i < CAMERA_FLOATS; i++) dot += entry->before[i] * entry->now[i];
    for (int i = CAMERA_ROTATION; i < CAMERA_FLOATS; i++) {
        place[i] = entry->before[i] * (dot < 0.0f ? -1.0f : 1.0f) + entry->now[i];
        length += place[i] * place[i];
    }
    length = sqrtf(length);
    for (int i = CAMERA_ROTATION; i < CAMERA_FLOATS; i++) place[i] = length > 0.0f ? place[i] / length : entry->now[i];
    return 1;
}

/* the node a camera follows: noted, and halfway when it moved; 1 when placed */
static int g7_place_followed(Context *ctx, Camera *entry) {
    uint32_t node = mem_read32(ctx, entry->camera + CAMERA_NODE);
    int known = node != 0 && node == entry->node && entry->node_noted_tick + 1 == g7.tick;
    entry->node = node;
    if (node == 0) return 0;
    if (known) memcpy(entry->followed.before, entry->followed.now, sizeof entry->followed.now);
    g7_read_floats(ctx, node + NODE_LOCAL, entry->followed.now, LOCAL_FLOATS);
    entry->node_noted_tick = g7.tick;
    if (!known || (g7_flags() & G7_TEST_SAME) || memcmp(entry->followed.before, entry->followed.now, sizeof entry->followed.now) == 0)
        return 0;
    float move = g7_move(&entry->followed);
    if (move > g7.longest_camera_move) g7.longest_camera_move = move;
    if (move > CAMERA_JUMP_UNITS) return 0;
    float local[LOCAL_FLOATS];
    g7_between(&entry->followed, local);
    g7_write_floats(ctx, node + NODE_LOCAL, local, LOCAL_FLOATS);
    return 1;
}

/* the cameras asked for lately, halfway (or back where tick N has them) */
static void g7_place_cameras(Context *ctx, int back) {
    for (int i = 0; i < MAX_CAMERAS; i++) {
        Camera *entry = &g7.cameras[i];
        if (entry->camera == 0) continue;
        if (back) {
            if (entry->placed & 1) g7_write_floats(ctx, entry->camera + CAMERA_PLACE, entry->now, CAMERA_FLOATS);
            if (entry->placed & 2) g7_write_floats(ctx, entry->node + NODE_LOCAL, entry->followed.now, LOCAL_FLOATS);
            entry->placed = 0;
            continue;
        }
        if (entry->seen_tick + 1 < g7.tick || mem_read32(ctx, entry->camera) != entry->class_word) continue;
        int known = entry->noted_tick + 1 == g7.tick;
        if (known) memcpy(entry->before, entry->now, sizeof entry->now);
        g7_read_floats(ctx, entry->camera + CAMERA_PLACE, entry->now, CAMERA_FLOATS);
        entry->noted_tick = g7.tick;
        float place[CAMERA_FLOATS];
        if (known && !(g7_flags() & G7_TEST_SAME) && g7_camera_between(entry, place)) {
            g7_write_floats(ctx, entry->camera + CAMERA_PLACE, place, CAMERA_FLOATS);
            entry->placed |= 1;
        }
        if (g7_place_followed(ctx, entry)) entry->placed |= 2;
        if (entry->placed) g7.cameras_placed++;
    }
}

/* ---- render paths' cameras ------------------------------------------------------------------- */

/* notes a path (or player) that takes its camera in this tick's update, and where its matrices are */
static void g7_path_seen(Context *ctx, uint32_t path, uint32_t projection, uint32_t view) {
    if (g7.phase != PHASE_UPDATE || view == 0) return;
    uint32_t class_word = mem_read32(ctx, path);
    Path *free_entry = NULL, *seen = NULL;
    for (int i = 0; i < MAX_PATHS; i++) {
        Path *entry = &g7.paths[i];
        if (entry->path == path && entry->class_word == class_word && entry->projection == projection && entry->view == view) seen = entry;
        else if (!free_entry && (entry->path == 0 || entry->seen_tick + 2 < g7.tick)) free_entry = entry;
    }
    if (!seen && free_entry) {
        memset(free_entry, 0, sizeof *free_entry);
        free_entry->path = path;
        free_entry->class_word = class_word;
        free_entry->projection = projection;
        free_entry->view = view;
        seen = free_entry;
    }
    if (seen) seen->seen_tick = g7.tick;
}

RECOMP_OVERRIDE(0x00336910) {
    uint32_t matrices = mem_read32(ctx, ctx->r[0] + PATH_DATA) + PATH_MATRICES;
    g7_path_seen(ctx, ctx->r[0], matrices, matrices + 4u * PATH_VIEW);
    TAIL_CALL(G7_PATH_SET_CAMERA_ORIGINAL);
}

RECOMP_OVERRIDE_IN(SequencePlayer, 0x0000EC3C) {
    uint32_t drawing = mem_read32(ctx, ctx->r[0] + SEQUENCE_DRAWING);
    if (drawing) g7_path_seen(ctx, ctx->r[0], drawing + DRAWING_PROJECTION, drawing + DRAWING_VIEW);
    TAIL_CALL(G7_SEQUENCE_CAMERA_ORIGINAL);
}

/* a 3x3 rotation (rows of a 3x4 view) as a quaternion x y z w */
static void g7_rotation_quaternion(const float *view, float *q) {
    float m00 = view[0], m01 = view[1], m02 = view[2], m10 = view[4], m11 = view[5], m12 = view[6];
    float m20 = view[8], m21 = view[9], m22 = view[10], trace = m00 + m11 + m22, s;
    if (trace > 0.0f) {
        s = 2.0f * sqrtf(trace + 1.0f);
        q[0] = (m21 - m12) / s; q[1] = (m02 - m20) / s; q[2] = (m10 - m01) / s; q[3] = 0.25f * s;
    } else if (m00 > m11 && m00 > m22) {
        s = 2.0f * sqrtf(1.0f + m00 - m11 - m22);
        q[0] = 0.25f * s; q[1] = (m01 + m10) / s; q[2] = (m02 + m20) / s; q[3] = (m21 - m12) / s;
    } else if (m11 > m22) {
        s = 2.0f * sqrtf(1.0f + m11 - m00 - m22);
        q[0] = (m01 + m10) / s; q[1] = 0.25f * s; q[2] = (m12 + m21) / s; q[3] = (m02 - m20) / s;
    } else {
        s = 2.0f * sqrtf(1.0f + m22 - m00 - m11);
        q[0] = (m02 + m20) / s; q[1] = (m12 + m21) / s; q[2] = 0.25f * s; q[3] = (m10 - m01) / s;
    }
}

/* the camera's position a view has: the view moves the world by minus the rotated position */
static void g7_view_position(const float *view, float *position) {
    for (int j = 0; j < 3; j++)
        position[j] = -(view[j] * view[3] + view[4 + j] * view[7] + view[8 + j] * view[11]);
}

/* the view halfway: the midpoint of the rotations and of the positions; 0 for a cut */
static int g7_view_between(const float *before, const float *now, float *view) {
    float q0[4], q1[4], p0[3], p1[3], dot = 0.0f, move = 0.0f;
    g7_rotation_quaternion(before, q0);
    g7_rotation_quaternion(now, q1);
    g7_view_position(before, p0);
    g7_view_position(now, p1);
    for (int i = 0; i < 4; i++) dot += q0[i] * q1[i];
    for (int i = 0; i < 3; i++) move += (p1[i] - p0[i]) * (p1[i] - p0[i]);
    move = sqrtf(move);
    if (move > g7.longest_camera_move) g7.longest_camera_move = move;
    if (move > CAMERA_JUMP_UNITS || fabsf(dot) < PATH_CUT_HALF_COS) return 0;
    float q[4], length = 0.0f, p[3];
    for (int i = 0; i < 4; i++) {
        q[i] = q0[i] * (dot < 0.0f ? -1.0f : 1.0f) + q1[i];
        length += q[i] * q[i];
    }
    length = sqrtf(length);
    for (int i = 0; i < 4; i++) q[i] /= length;
    for (int i = 0; i < 3; i++) p[i] = 0.5f * (p0[i] + p1[i]);
    float x = q[0], y = q[1], z = q[2], w = q[3];
    float r[9] = {
        1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w),
        2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w),
        2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y) };
    for (int i = 0; i < 3; i++) {
        for (int j = 0; j < 3; j++) view[4 * i + j] = r[3 * i + j];
        view[4 * i + 3] = -(r[3 * i] * p[0] + r[3 * i + 1] * p[1] + r[3 * i + 2] * p[2]);
    }
    return 1;
}

/* a path's matrices from memory, or to it */
static void g7_path_read(Context *ctx, const Path *entry, float *matrices) {
    g7_read_floats(ctx, entry->projection, &matrices[PATH_PROJECTION], PATH_VIEW - PATH_PROJECTION);
    g7_read_floats(ctx, entry->view, &matrices[PATH_VIEW], PATH_FLOATS - PATH_VIEW);
}

static void g7_path_write(Context *ctx, const Path *entry, const float *matrices) {
    g7_write_floats(ctx, entry->projection, &matrices[PATH_PROJECTION], PATH_VIEW - PATH_PROJECTION);
    g7_write_floats(ctx, entry->view, &matrices[PATH_VIEW], PATH_FLOATS - PATH_VIEW);
}

/* the paths that took their camera in this tick's update, halfway (or back where tick N has
   them). paths may share their matrices, so all are read before any is written. the projection
   goes halfway element by element: a change of field of view is not exactly halved that way,
   though nearly for the small change of one tick */
static void g7_place_paths(Context *ctx, int back) {
    int known[MAX_PATHS] = { 0 };
    for (int i = 0; i < MAX_PATHS; i++) {
        Path *entry = &g7.paths[i];
        if (entry->path == 0 || back || entry->seen_tick != g7.tick || mem_read32(ctx, entry->path) != entry->class_word) continue;
        known[i] = entry->noted_tick + 1 == g7.tick ? 1 : -1;
        if (known[i] > 0) memcpy(entry->before, entry->now, sizeof entry->now);
        g7_path_read(ctx, entry, entry->now);
        entry->noted_tick = g7.tick;
    }
    for (int i = 0; i < MAX_PATHS; i++) {
        Path *entry = &g7.paths[i];
        if (entry->path == 0) continue;
        if (back) {
            if (entry->placed) g7_path_write(ctx, entry, entry->now);
            entry->placed = 0;
            continue;
        }
        if (known[i] <= 0 || (g7_flags() & G7_TEST_SAME) || memcmp(entry->before, entry->now, sizeof entry->now) == 0) continue;
        float matrices[PATH_FLOATS];
        if (!g7_view_between(&entry->before[PATH_VIEW], &entry->now[PATH_VIEW], &matrices[PATH_VIEW])) continue;
        for (int j = PATH_PROJECTION; j < PATH_VIEW; j++) matrices[j] = 0.5f * (entry->before[j] + entry->now[j]);
        g7_path_write(ctx, entry, matrices);
        entry->placed = 1;
        g7.paths_placed++;
    }
}

/* ---- fades ------------------------------------------------------------------------------------ */

RECOMP_OVERRIDE(0x003C27AC) {
    if (g7.phase == PHASE_UPDATE) {
        uint32_t fade = ctx->r[0];
        Fade *free_entry = NULL, *seen = NULL;
        for (int i = 0; i < MAX_FADES; i++) {
            Fade *entry = &g7.fades[i];
            if (entry->fade == fade) seen = entry;
            else if (!free_entry && entry->seen_tick + 2 < g7.tick) free_entry = entry;
        }
        if (!seen && free_entry) {
            memset(free_entry, 0, sizeof *free_entry);
            free_entry->fade = fade;
            seen = free_entry;
        }
        if (seen) seen->seen_tick = g7.tick;
        g7.fade_updating = seen;
    }
    TAIL_CALL(G7_FADE_UPDATE_ORIGINAL);
}

RECOMP_OVERRIDE(0x002A79A8) {
    Fade *fade = g7.fade_updating;
    if (g7.phase == PHASE_UPDATE && fade && fade->seen_tick == g7.tick && ctx->r[14] - G7_PANE_COLORS < PANE_COLORS_BYTES) {
        fade->pane = ctx->r[0];
        fade->pane_tick = g7.tick;
    }
    TAIL_CALL(G7_PICTURE_COLOR_ORIGINAL);
}

/* a colour float as the game makes a byte of it (vcvt.u32.f32: truncated, saturating) */
static uint32_t g7_color_byte(float value) {
    if (!(value > 0.0f)) return 0;
    if (value >= 4294967040.0f) return 0xFFu;
    return (uint32_t)value & 0xFFu;
}

static uint32_t g7_color_word(const float *color) {
    return g7_color_byte(color[0]) | g7_color_byte(color[1]) << 8 | g7_color_byte(color[2]) << 16 | g7_color_byte(color[3]) << 24;
}

/* the colour fades that stepped this tick, half a step back (or back where tick N has them). a
   fade is only touched when its pane's four colours are exactly the colour tick N gave it.
   Unknown: the first tick of a fade shows start + step / 2, which is halfway only when the
   picture before showed the start colour */
static void g7_place_fades(Context *ctx, int back) {
    for (int i = 0; i < MAX_FADES; i++) {
        Fade *entry = &g7.fades[i];
        if (entry->fade == 0) continue;
        if (back) {
            if (entry->placed)
                for (int corner = 0; corner < PICTURE_CORNERS; corner++)
                    mem_write32(ctx, entry->pane + PICTURE_COLORS + 4u * (uint32_t)corner, entry->shown[corner]);
            entry->placed = 0;
            continue;
        }
        uint32_t fade = entry->fade, state = mem_read32(ctx, fade + FADE_STATE);
        uint32_t done = mem_read32(ctx, fade + FADE_DONE), ticks = mem_read32(ctx, fade + FADE_TICKS);
        if (entry->seen_tick != g7.tick || entry->pane_tick != g7.tick || mem_read8(ctx, fade + FADE_STILL) != 0
            || (state != FADE_STATE_OUT && state != FADE_STATE_IN) || mem_read32(ctx, fade + FADE_TYPE) != FADE_TYPE_COLOR
            || done == 0 || done > ticks)
            continue;
        float color[FADE_COLOR_FLOATS], step[FADE_COLOR_FLOATS], halfway[FADE_COLOR_FLOATS];
        g7_read_floats(ctx, fade + FADE_COLOR, color, FADE_COLOR_FLOATS);
        g7_read_floats(ctx, fade + FADE_STEP, step, FADE_COLOR_FLOATS);
        for (int c = 0; c < FADE_COLOR_FLOATS; c++) halfway[c] = color[c] - 0.5f * step[c];
        uint32_t shown = g7_color_word(color);
        int same = 1;
        for (int corner = 0; corner < PICTURE_CORNERS; corner++) {
            entry->shown[corner] = mem_read32(ctx, entry->pane + PICTURE_COLORS + 4u * (uint32_t)corner);
            same &= entry->shown[corner] == shown;
        }
        if (!same) continue;
        for (int corner = 0; corner < PICTURE_CORNERS; corner++)
            mem_write32(ctx, entry->pane + PICTURE_COLORS + 4u * (uint32_t)corner, g7_color_word(halfway));
        entry->placed = 1;
        g7.fades_placed++;
    }
}

/* ---- layouts ------------------------------------------------------------------------------------ */

/* the update is about to update a layout's work: the frames of its slots that step, and the call
   that sets its panes from them */
static void g7_layout_seen(Context *ctx, uint32_t work) {
    uint32_t core = mem_read32(ctx, work + LYTWK_CORE);
    if (core == 0 || mem_read8(ctx, core + LYTWK_CORE_STILL) != 0) return;
    uint32_t layout = mem_read32(ctx, core + CORE_LAYOUT);
    /* the host may enter an override twice for one call: the same layout twice running is that */
    if (layout == 0 || (g7.layout_count > 0 && g7.layouts[g7.layout_count - 1].r0 == layout)) return;
    Frame *frames = g7.frames[g7.current];
    int *frame_count = &g7.frame_counts[g7.current];
    int again = 0;
    for (int i = 0; i < g7.layout_count; i++) {
        if (g7.layouts[i].r0 != layout) continue;
        /* updated twice in a tick: the picture shows the frames this update applies, so they are
           noted afresh, and the call made again stays the one noted */
        for (int f = 0; f < *frame_count; f++)
            if (frames[f].core == core) frames[f].at = 0;
        again = 1;
        break;
    }
    if (!again && g7.layout_count == MAX_LAYOUTS) return;
    int first = *frame_count;
    uint32_t slots = mem_read32(ctx, core + CORE_SLOTS), count = mem_read32(ctx, core + CORE_SLOT_COUNT);
    for (uint32_t i = 0; i < count && *frame_count < MAX_FRAMES; i++) {
        uint32_t slot = slots + SLOT_BYTES * i, animation = mem_read32(ctx, slot + SLOT_ANIMATION);
        int steps = animation != 0;
        for (uint32_t b = 0; b < SLOT_FLAG_BYTES; b++) steps = steps && mem_read8(ctx, slot + b) != 0;
        float speed;
        g7_read_floats(ctx, slot + SLOT_SPEED, &speed, 1);
        if (!steps || speed == 0.0f) continue;
        Frame *frame = &frames[(*frame_count)++];
        *frame = (Frame){ .core = core, .at = animation + ANIMATION_FRAME, .speed = speed, .again = (uint8_t)again };
        g7_read_floats(ctx, frame->at, &frame->shown, 1);
    }
    if (again || *frame_count == first) return;
    uint32_t apply = mem_read32(ctx, mem_read32(ctx, layout) + LAYOUT_APPLY);
    g7.layouts[g7.layout_count++] = (Call){ apply, layout, apply };
}

RECOMP_OVERRIDE(0x00350CD8) {
    if (g7.phase == PHASE_UPDATE) g7_layout_seen(ctx, ctx->r[0]);
    TAIL_CALL(G7_LAYOUT_UPDATE_ORIGINAL);
}

/* a menu cursor's LytWk, which the cursor's update updates as its last act */
static void g7_cursor_seen(Context *ctx, uint32_t cursor) {
    uint32_t work = cursor ? mem_read32(ctx, cursor + CURSOR_LYTWK) : 0u;
    if (g7.phase == PHASE_UPDATE && work != 0) g7_layout_seen(ctx, work);
}

RECOMP_OVERRIDE(0x002E9CCC) {
    g7_cursor_seen(ctx, ctx->r[0]);
    TAIL_CALL(G7_MENU_CURSOR_UPDATE_ORIGINAL);
}

RECOMP_OVERRIDE(0x002E9CC4) {
    g7_cursor_seen(ctx, mem_read32(ctx, ctx->r[0] + NETAPP_CURSOR));
    TAIL_CALL(G7_NETAPP_CURSOR_UPDATE_ORIGINAL);
}

/* the update is over: where each frame stepped to, and whether it is the frame the tick before
   showed plus that tick's speed, as the game's step adds them (so not where a slot stops at its end
   or loops, nor a slot's first tick: those ticks keep their picture). Unknown: a slot set by code this tick to that
   very frame would be taken for a step */
static void g7_frames_stepped(Context *ctx) {
    const Frame *before = g7.frames[!g7.current];
    int before_count = g7.frame_counts[!g7.current];
    g7.frames_halfway = 0;
    for (int f = 0; f < g7.frame_counts[g7.current]; f++) {
        Frame *frame = &g7.frames[g7.current][f];
        if (frame->at == 0) continue;
        g7_read_floats(ctx, frame->at, &frame->stepped, 1);
        for (int b = 0; b < before_count; b++) {
            if (before[b].at != frame->at) continue;
            frame->halfway = !frame->again && before[b].shown + before[b].speed == frame->shown;
            frame->midpoint = 0.5f * (before[b].shown + frame->shown);
            break;
        }
        g7.frames_halfway += frame->halfway;
    }
}

enum { FRAMES_HALFWAY, FRAMES_SHOWN, FRAMES_STEPPED };

/* puts every noted frame halfway (or, with none, at the frame the tick shows), or at the frame the
   tick shows, or where the step left it. every one, as the calls made again apply all frames of
   their layouts: a frame left where it stepped to would show the next tick's */
static void g7_place_frames(Context *ctx, int which) {
    for (int f = 0; f < g7.frame_counts[g7.current]; f++) {
        const Frame *frame = &g7.frames[g7.current][f];
        if (frame->at == 0) continue;
        float value = which == FRAMES_HALFWAY ? (frame->halfway ? frame->midpoint : frame->shown)
            : which == FRAMES_SHOWN ? frame->shown : frame->stepped;
        g7_write_floats(ctx, frame->at, &value, 1);
    }
}

/* ---- the pass, kept on the guest stack ------------------------------------------------------- */

/* a record below the stack pointer while a pass's steps run, so that a state saved part way holds
   where it is: one at the loop body's level, and one at the draw's while the traversals run again
   before it */
enum { RECORD_MAGIC, RECORD_STEP, RECORD_LINK, RECORD_ARGUMENT, RECORD_RESULT, RECORD_NEXT, RECORD_WORDS };
#define RECORD_BYTES (4u * RECORD_WORDS)
#define RECORD_MAGIC_VALUE 0x37364E47u /* "GN67" */
enum { STEP_BODY = 1, STEP_BACK, STEP_DRAW, STEP_WAIT, STEP_SWAP, STEP_HALFWAY };

/* the step's word holds the step and, above it, the tick the record was made in mixed with a number
   of this run's own: the notes of a pass are in this process, so a record in a loaded state is not
   to be taken for one whose notes are here. the record keeps its size, and one made before it held
   this reads as stale. the top bit keeps the token from ever being 0 */
#define STEP_BITS 8
#define STEP_MASK ((1u << STEP_BITS) - 1u)

static uint32_t g7_token(void) {
    static uint32_t run;
    if (run == 0) run = ((uint32_t)time(NULL) * 0x9E3779B1u ^ (uint32_t)(uintptr_t)&run) | 1u;
    return 0x800000u | ((g7.tick ^ run) & 0x7FFFFFu);
}

static uint32_t g7_record(Context *ctx, int word) { return mem_read32(ctx, ctx->r[13] + 4u * (uint32_t)word); }
static void g7_record_set(Context *ctx, int word, uint32_t value) { mem_write32(ctx, ctx->r[13] + 4u * (uint32_t)word, value); }

static void g7_push(Context *ctx, uint32_t link, uint32_t argument) {
    ctx->r[13] -= RECORD_BYTES;
    g7_record_set(ctx, RECORD_MAGIC, RECORD_MAGIC_VALUE);
    g7_record_set(ctx, RECORD_STEP, g7_token() << STEP_BITS);
    g7_record_set(ctx, RECORD_LINK, link);
    g7_record_set(ctx, RECORD_ARGUMENT, argument);
    g7_record_set(ctx, RECORD_RESULT, 0);
    g7_record_set(ctx, RECORD_NEXT, 0);
}

static void g7_set_step(Context *ctx, int step) {
    g7_record_set(ctx, RECORD_STEP, (g7_record(ctx, RECORD_STEP) & ~STEP_MASK) | (uint32_t)step);
}

static void g7_pop(Context *ctx) {
    g7_record_set(ctx, RECORD_MAGIC, 0);
    ctx->r[13] += RECORD_BYTES;
}

/* makes a guest call that returns to TRAMPOLINE, with the step it is part of noted */
static uint32_t g7_call(Context *ctx, uint32_t function, uint32_t r0, int step) {
    g7_set_step(ctx, step);
    ctx->r[0] = r0;
    ctx->r[14] = TRAMPOLINE;
    ctx->r[15] = function;
    ctx->thumb = 0;
    TAIL_CALL(recomp_call);
}

/* makes one of the update's calls again */
static uint32_t g7_call_again(Context *ctx, const Call *call, int step) {
    g7_set_step(ctx, step);
    ctx->r[0] = call->r0;
    ctx->r[1] = call->r1;
    ctx->r[14] = TRAMPOLINE;
    ctx->r[15] = call->function;
    ctx->thumb = 0;
    TAIL_CALL(recomp_call);
}

/* the next of the calls a step makes again: the update's traversals, then, while halfway frames
   are set, its layouts'; 0 when done */
static int g7_next_call(Context *ctx, Call *call) {
    uint32_t next = g7_record(ctx, RECORD_NEXT), traversals = (uint32_t)g7.traversal_count;
    uint32_t layouts = g7.frames_placed ? (uint32_t)g7.layout_count : 0u;
    if (next >= traversals + layouts) return 0;
    g7_record_set(ctx, RECORD_NEXT, next + 1);
    *call = next < traversals ? g7.traversals[next] : g7.layouts[next - traversals];
    return 1;
}

static void g7_log(const char *what) {
    if (g7.tick <= (uint32_t)g7_log_ticks())
        g7_print("gen7 native60: tick %u %s: nodes %d moved %d jumped %d longest %.3f traversals %d cameras %d paths %d fades %d longest %.3f layouts %d frames %d halfway %d%s; update %llu draw %llu of %u",
            g7.tick, what, g7.node_count, g7.moved_count, g7.jumped_count, g7.longest_move, g7.traversal_count, g7.cameras_placed, g7.paths_placed, g7.fades_placed,
            g7.longest_camera_move, g7.layout_count, g7.frame_counts[g7.current], g7.frames_halfway, g7.full ? " FULL" : "",
            (unsigned long long)g7.update_cost, (unsigned long long)g7.draw_cost, REFRESH_TICKS);
}

/* ticks left to the game, logged when why (frame mode << 8 | mode asked for) changes or a tick of
   the 30 fps mode came between, while ticks are logged */
static uint32_t g7_passed_last = ~0u;

static void g7_log_passed(uint32_t why) {
    if (why == g7_passed_last || g7.tick > (uint32_t)g7_log_ticks()) return;
    g7_passed_last = why;
    g7_print("gen7 native60: after tick %u, ticks left to the game: frame mode %u, asked %u", g7.tick, why >> 8, why & 0xFFu);
}

RECOMP_OVERRIDE(0x0031FF54) {
    /* the host stopped the body before its first instruction, in a call made from here: go on with it */
    if (ctx->r[14] == TRAMPOLINE) TAIL_CALL(G7_LOOP_ORIGINAL);
    uint32_t game_manager = mem_read32(ctx, ctx->r[0] + APP_GAME_MANAGER);
    g7.phase = PHASE_NONE;
    g7.short_wait = 0;
    if (!(g7_flags() & G7_ENABLED) || game_manager == 0) TAIL_CALL(G7_LOOP_ORIGINAL);
    uint32_t frame_mode = mem_read8(ctx, game_manager + GM_FRAME_MODE), asked = mem_read8(ctx, game_manager + GM_FRAME_MODE_ASKED);
    if (frame_mode != FRAME_MODE_30 || asked != FRAME_MODE_NONE) {
        g7_log_passed(frame_mode << 8 | asked);
        TAIL_CALL(G7_LOOP_ORIGINAL);
    }
    g7_passed_last = ~0u;
    /* a new tick: this tick's table is the one two ticks old, emptied */
    g7.tick++;
    g7.current = !g7.current;
    memset(g7.tables[g7.current], 0, sizeof g7.tables[g7.current]);
    g7.node_count = g7.full = g7.traversal_count = g7.moved_count = g7.jumped_count = g7.cameras_placed = g7.paths_placed = g7.fades_placed = 0;
    g7.longest_move = g7.longest_camera_move = 0.0f;
    g7.placed = g7.whole = g7.timing_draw = g7.frames_placed = 0;
    g7.layout_count = g7.frame_counts[g7.current] = g7.frames_halfway = 0;
    g7.tick_began = g7_clock(ctx);
    g7.phase = (g7_flags() & G7_HALFWAY) ? PHASE_UPDATE : PHASE_DRAW;
    g7.short_wait = 1;
    uint32_t link = ctx->r[14], app = ctx->r[0];
    g7_push(ctx, link, game_manager);
    return g7_call(ctx, G7_LOOP, app, STEP_BODY);
}

/* the update is done and the process draws: the halfway state first, the update's traversals
   again, and then the draw itself */
RECOMP_OVERRIDE(0x003EEC94) {
    if (g7.phase != PHASE_UPDATE) TAIL_CALL(G7_DRAW_ORIGINAL);
    g7.phase = PHASE_DRAW;
    g7_frames_stepped(ctx);
    g7.update_cost = g7_clock(ctx) - g7.tick_began;
    if ((float)(g7.update_cost + g7.draw_cost) > REFRESH_ROOM * (float)REFRESH_TICKS) {
        /* no time for a second picture: the body waits its two refreshes, and the pass ends with it */
        g7.whole = 1;
        g7.short_wait = 0;
        g7_log("no time");
        g7_draw_begins(ctx);
        TAIL_CALL(G7_DRAW_ORIGINAL);
    }
    g7_place_cameras(ctx, 0);
    g7_place_paths(ctx, 0);
    g7_place_fades(ctx, 0);
    g7.placed = 1;
    int nodes = !g7.full && g7.traversal_count > 0;
    if (nodes) g7.moved_count = g7_place(ctx, 0);
    if (g7.frames_halfway > 0) {
        g7_place_frames(ctx, FRAMES_HALFWAY);
        g7.frames_placed = 1;
    }
    if (!nodes && !g7.frames_placed) {
        g7_log("cameras only");
        g7_draw_begins(ctx);
        TAIL_CALL(G7_DRAW_ORIGINAL);
    }
    g7_log("halfway");
    g7_draw_begins(ctx);
    g7.phase = PHASE_REPLAY;
    g7_push(ctx, ctx->r[14], ctx->r[0]);
    g7_record_set(ctx, RECORD_NEXT, nodes ? 0u : (uint32_t)g7.traversal_count);
    Call call;
    g7_next_call(ctx, &call);
    return g7_call_again(ctx, &call, STEP_HALFWAY);
}

/* the wait of a pass is one refresh long: the game manager says 60 fps mode while it runs. it is
   put back as soon as the wait returns to TRAMPOLINE, or, for the body's own wait, when the body does */
RECOMP_OVERRIDE(0x003EF408) {
    if (g7.timing_draw) g7.draw_cost = g7_clock(ctx) - g7.draw_began;
    g7.timing_draw = 0;
    if (g7.short_wait && mem_read8(ctx, ctx->r[0] + GM_FRAME_MODE) == FRAME_MODE_30)
        mem_write8(ctx, ctx->r[0] + GM_FRAME_MODE, FRAME_MODE_60);
    TAIL_CALL(G7_WAIT_ORIGINAL);
}

RECOMP_OVERRIDE(0x003F3B28) {
    if (g7_record(ctx, RECORD_MAGIC) != RECORD_MAGIC_VALUE) RETURN_TO(ctx->r[14]);
    uint32_t word = g7_record(ctx, RECORD_STEP), step = word & STEP_MASK;
    /* a state loaded part way: what was noted is gone, so nothing noted is written or called again.
       the draw, the wait and the swap still run; values already put halfway stay as the state has them */
    int stale = word >> STEP_BITS != g7_token();
    if (stale)
        g7_print("gen7 native60: a state loaded part way through a pass, at step %u, call %u", step, g7_record(ctx, RECORD_NEXT));
    Call call;
    if (step == STEP_HALFWAY) {
        /* the draw's own record: the calls again, then the draw, returning where the process called it */
        if (!stale && g7_next_call(ctx, &call)) return g7_call_again(ctx, &call, STEP_HALFWAY);
        uint32_t link = g7_record(ctx, RECORD_LINK), game_manager = g7_record(ctx, RECORD_ARGUMENT);
        g7_pop(ctx);
        g7.phase = PHASE_DRAW;
        /* the panes have the halfway frames now; the frames go back to where the update left them */
        if (!stale && g7.frames_placed) g7_place_frames(ctx, FRAMES_STEPPED);
        ctx->r[0] = game_manager;
        ctx->r[14] = link;
        TAIL_CALL(G7_DRAW_ORIGINAL);
    }
    uint32_t game_manager = g7_record(ctx, RECORD_ARGUMENT);
    /* every wait a pass makes ran in 60 fps mode, and nothing the game does in a tick changes the mode
       but the process, at its start, which a pass is not begun for */
    mem_write8(ctx, game_manager + GM_FRAME_MODE, FRAME_MODE_30);
    g7.short_wait = 0;
    g7.phase = PHASE_DRAW;
    switch (step) {
    case STEP_BODY:
        g7_record_set(ctx, RECORD_RESULT, ctx->r[0]);
        if (ctx->r[0] == 0 || (!stale && g7.whole)) break;
        g7_draw_begins(ctx);
        /* tick N again: its local transforms, and the update's traversals once more */
        g7_record_set(ctx, RECORD_NEXT, g7.placed && !g7.full ? 0u : (uint32_t)g7.traversal_count);
        if (!stale && g7.placed) {
            g7_place_cameras(ctx, 1);
            g7_place_paths(ctx, 1);
            g7_place_fades(ctx, 1);
            if (!g7.full) g7_place(ctx, 1);
        }
        if (!stale && g7.frames_placed) g7_place_frames(ctx, FRAMES_SHOWN);
        g7.placed = 0;
        /* fall through */
    case STEP_BACK:
        if (!stale && g7_next_call(ctx, &call)) return g7_call_again(ctx, &call, STEP_BACK);
        if (!stale && g7.frames_placed) {
            g7_place_frames(ctx, FRAMES_STEPPED);
            g7.frames_placed = 0;
        }
        if (mem_read32(ctx, game_manager + GM_DRAW_OFF) == 0)
            return g7_call(ctx, G7_DRAW, game_manager, STEP_DRAW);
        /* fall through: no draw, the refresh is waited for all the same */
    case STEP_DRAW:
        g7.short_wait = 1;
        return g7_call(ctx, G7_WAIT, game_manager, STEP_WAIT);
    case STEP_WAIT:
        return g7_call(ctx, G7_SWAP, game_manager, STEP_SWAP);
    default:
        break;
    }
    uint32_t link = g7_record(ctx, RECORD_LINK);
    ctx->r[0] = g7_record(ctx, RECORD_RESULT);
    g7_pop(ctx);
    g7.phase = PHASE_NONE;
    RETURN_TO(link);
}
