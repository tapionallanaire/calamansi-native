/* X and Y Legacy, built on X and Y 1.5: written by tools/pokemon_native60.py from titles/0004000000055D00/overrides/cartridge-0/native60.c, which is the one to edit. */
/* Native 60 fps at the game's own speed, for Pokemon Omega Ruby and Alpha Sapphire USA rev3
 * (000400000011C400 / 000400000011C500; the two share their static code, so one file serves both).
 *
 * THIS COPY is for Pokemon X and Y USA rev0 (0004000000055D00 / 0004000000055E00; X and Y differ in 28
 * bytes of code, none in a function or table used here, so one file serves both). It is the ORAS file with
 * every address and struct offset moved to X's. How each was mapped (function
 * bodies compared instruction by instruction against AS rev3, callers and vtable slots counted on both
 * sides, data tables by the functions they hold). The
 * environment switches keep their ORAS_NATIVE60* names. Offsets that differ from ORAS: a model's
 * translation and slots (+8: 0x138, 0x144) and an animation's fields from its frame on (+4).
 *
 * What the game does: in its 30 fps mode the main loop runs the
 * whole update on one refresh and draws nothing, then draws that state on the next refresh. All
 * matrices the draw reads are worked out in the update, so drawing twice shows the same picture.
 *
 * What this does: after the update of tick N it puts what moved halfway between tick N-1 and
 * tick N, has the game work its matrices out again with its own code, draws that picture on the
 * update's refresh, and then puts tick N back, worked out again, for the game's own draw on the
 * next refresh. The game's logic is untouched: every tick ends in exactly the state it would
 * have, so speed, timers, scripts and random numbers stay as they are.
 *
 *   refresh A:  update N  ->  halfway state, matrices  ->  draw  ->  state N, matrices
 *   refresh B:  the game's own draw of state N
 *
 * Halfway today:
 *   - the animations the scene steps as it works its models out, those of a scene group and
 *     those in a model's slots: stepped half their step and evaluated by the game's own code,
 *     not blended;
 *   - the bone matrices the update writes outright for the draw: the characters' own (their
 *     code works each bone's world matrix out and copies it into the model) and the shadows
 *     under them. Each matrix goes halfway between its two ticks, so a character's place is the
 *     midpoint and its pose a blend of two poses, not a pose of its own;
 *   - the translation of every model whose world matrix the update worked out, and the
 *     points the cameras are given (where the draw's camera is and what it looks at), the
 *     midpoint;
 *   - what the draw steps by itself, the layouts that draw fades and wipes: half a step in each
 *     of the tick's two draws, also while the field has stopped working its scene out;
 *   - the animations of 2D layouts the update steps (a trainer's portrait and the streaks
 *     behind it, windows): their frames half a step on, and the game's own code sets the
 *     layout's panes and materials from them, not blended;
 *   - the places of those layouts' panes that the game's code sets by itself (the battle's HP
 *     bars sliding in), the midpoint;
 *   - a cutscene's camera, whose animation the scene evaluates before it steps it: evaluated
 *     half a step back, and left out next to a cut, where that is a place in neither shot;
 *   - node animations that code puts at a frame outright every tick (the opening movie's
 *     camera, the title's logo): put at the frame half a tick back by the game's own function,
 *     a real half step, not blended;
 *   - the animations of characters, by evaluating them half a step back with the game's
 *     evaluator: written, off (N60_ANIMATION), untested.
 *
 * How it runs: an override may be left for good while a guest call it made is stopped by the
 * host, so nothing here goes on in C after a guest call. Every guest call is made to return to
 * the main loop's own address, which enters the main loop's override again; a record on the
 * guest stack (FRAME_*) says which step comes next, so a save state taken part way holds it.
 * The host may also enter an override twice for one call of the game's; N60_ONCE sees to that.
 *
 * ORAS_NATIVE60 in the environment is a mask of N60_* bits for testing, N60_DEFAULT without it.
 * ORAS_NATIVE60_PART=<part> puts the halfway picture elsewhere between the ticks.
 * ORAS_NATIVE60_LOG=<ticks> prints what each of the first ticks noted, to logcat (tag native60) or stderr.
 */
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "overrides.h"

/* ---- the game's functions and fields ------------------------------------------------------ */

/* the per-refresh main loop: r0 the loop object */
#define N60_MAIN_LOOP 0x0010E4F4u
#define N60_MAIN_LOOP_ORIGINAL RECOMP_ORIGINAL(0x0010E4F4)
#define LOOP_FRAME_MODE 0x0Du   /* u8: 0 every refresh, 1 every other */
#define LOOP_ODD_REFRESH 0x0Eu  /* u8: flipped on entry in mode 1; 1 after the update's refresh */
#define LOOP_SCENES 0x14u       /* the scene manager */
#define LOOP_DRAW_STEP 0x10u    /* float: what each draw goes on by, 1 running and 0 paused */
#define SCENES_UPDATED 0x18u    /* set by the update; the draw refresh runs the scene's hook when set */
#define FRAME_MODE_EVERY_OTHER 1u

/* a model works out its world matrix from its scale, rotation and translation: r0 the model */
#define N60_MODEL_WORLD 0x00380E20u
#define N60_MODEL_WORLD_ORIGINAL RECOMP_ORIGINAL(0x00380E20)
#define MODEL_TRANSLATION 0x138u /* 3 floats */

/* the scene works out one group of its models, world matrices and skeletons: r0 the scene, r1 the group */
#define N60_SCENE_GROUP_ORIGINAL RECOMP_ORIGINAL(0x0037BE74)
#define N60_SCENE_GROUP 0x0037BE74u
/* and the scene works a group out as a camera sees it, which is what the draw reads: r0 the
   scene, r1 the group, r2 the renderer's camera. (it runs on into 0x3769A0, which the
   recompiled code never enters as a function, so an override there is not run.) */
#define N60_SCENE_VIEW_ORIGINAL RECOMP_ORIGINAL(0x00376950)
#define N60_SCENE_VIEW 0x00376950u

/* a scene group steps the animations of its models before working them out: r1 the group. each
   list is a range of pointers to objects that hold a frame, the frame before it and a step */
#define N60_GROUP_ANIMATE 0x002EDDD8u
#define N60_GROUP_ANIMATE_ORIGINAL RECOMP_ORIGINAL(0x002EDDD8)
#define PARTICLE_MODEL_FRAME 0x254u
#define PARTICLE_MODEL_FRAME_BEFORE 0x258u /* the frame before the group's last step */
static const struct { uint32_t list, frame, step; } GROUP_STEPPERS[] = {
    { 0xDCu, PARTICLE_MODEL_FRAME, 0x25Cu },
    { 0xCCu, 0x164u, 0x16Cu },
};
#define GROUP_STEPPER_LISTS (int)(sizeof GROUP_STEPPERS / sizeof GROUP_STEPPERS[0])

/* an animation object of a scene node steps itself (cutscenes: their cameras and props): r0 the
   object, with its frame and its step. the scene group's pass evaluates the node's animations
   at their frames first and steps them after (the camera of the cutscene in the player's
   bedroom), and some may be evaluated after their step as well */
#define N60_NODE_ANIMATE 0x002E957Cu
#define N60_NODE_ANIMATE_ORIGINAL RECOMP_ORIGINAL(0x002E957C)
#define NODE_ANIMATION_FRAME 0x38u
#define NODE_ANIMATION_STEP 0x40u

/* some code puts a node's animation at a frame outright every tick instead of giving it a step
   (the opening movie and the title, from DllSequence: the movie's camera, the logo): r0 what
   holds the animation, s0 the frame. it keeps the frame the animation had as the one before
   and marks it for the scene's pass, which applies it at that frame. the table's word for it
   (0x59B7F0) is this function itself, so calls through it enter the override */
#define N60_NODE_ANIMATION_AT 0x0038945Cu
#define N60_NODE_ANIMATION_AT_ORIGINAL RECOMP_ORIGINAL(0x0038945C)
/* a frame put further on than this in one tick is a cut or a start over, shown as it is */
#define NODE_FRAMES_MOST 4.0f

/* a model steps its animation slots and evaluates them, when its skeleton is worked out: r0 the
   model, whose slots are a count and an array of pointers to slots, each in use when it has an
   animation. (the model's function only branches on to the slots' own, 0x36B0AC, which the
   recompiled code does not enter as a function from there, so an override there is not run
   for a model.) */
#define N60_SLOTS_ANIMATE 0x003813E8u
#define N60_SLOTS_ANIMATE_ORIGINAL RECOMP_ORIGINAL(0x003813E8)
#define MODEL_SLOTS 0x144u
#define SLOTS_COUNT 0x04u
#define SLOTS_ARRAY 0x08u
#define SLOT_ANIMATION 0x1Cu
#define SLOT_FRAME 0x28u
/* the frame the slot is evaluated at: the scene evaluates a model's slots before it steps them,
   at the frame the step before left here, so the pose a tick draws is one step behind the frame */
#define SLOT_EVALUATED 0x2Cu
#define SLOT_STEP 0x30u

/* a bone of a model is given its world matrix outright, after the scene is worked out (the
   shadows under characters): r0 the model, r1 the bone, r2 the matrix, 12 floats */
#define N60_BONE_PLACE 0x00382508u
#define N60_BONE_PLACE_ORIGINAL RECOMP_ORIGINAL(0x00382508)
#define MODEL_BONE_MATRICES 0x4Cu
#define MATRIX_FLOATS 12
#define MATRIX_BYTES (4u * MATRIX_FLOATS)
static const int MATRIX_TRANSLATION[3] = { 3, 7, 11 };

/* a 3x4 matrix is copied: r0 from, r1 to. the characters' code copies the world matrix of each
   bone it has worked out into the model's skeleton with it, from the places between these two
   return addresses; the draw reads them there */
#define N60_MATRIX_COPY 0x004A0144u
#define N60_MATRIX_COPY_ORIGINAL RECOMP_ORIGINAL(0x004A0144)
#define CHARACTER_BONES_FIRST_RETURN 0x003A7FB0u
#define CHARACTER_BONES_LAST_RETURN 0x003A8188u

/* the camera the draw reads is told where it is and what it looks at, by the field's code
   every tick: r0 the camera, r1 the point (3 floats) */
#define N60_VIEW_POSITION_ORIGINAL RECOMP_ORIGINAL(0x0037C96C)
#define N60_VIEW_POSITION 0x0037C96Cu
#define N60_VIEW_TARGET_ORIGINAL RECOMP_ORIGINAL(0x0037C9C0)
#define N60_VIEW_TARGET 0x0037C9C0u
/* and works its view out from them: r0 a part of it, r1 the camera */
#define N60_VIEW_UPDATE_ORIGINAL RECOMP_ORIGINAL(0x00363F40)
#define N60_VIEW_UPDATE 0x00363F40u
/* and then the view and projection matrices the draw reads: r0 the camera */
#define N60_VIEW_MATRICES_ORIGINAL RECOMP_ORIGINAL(0x003609A8)
#define N60_VIEW_MATRICES 0x003609A8u
/* with r1 set it first works the camera's own matrix out from the place it was given */
#define VIEW_FROM_PLACE 1u
/* what a view's class has in its table for that: it sets r1 and runs on into N60_VIEW_MATRICES,
   so a call made through the table (a cutscene's camera passes, a battle's cameras) never
   enters the override of N60_VIEW_MATRICES, only this one */
#define N60_VIEW_FROM_PLACE 0x003609A0u
#define N60_VIEW_FROM_PLACE_ORIGINAL RECOMP_ORIGINAL(0x003609A0)
/* a view's own place, a 3x4 matrix: a cutscene's camera animation sets it */
#define VIEW_PLACE 0x12Cu
/* where in what N60_VIEW_POSITION is given the camera that N60_VIEW_MATRICES takes is */
#define AIMED_VIEW 0x90u
/* a view is known by its class, its first word. what N60_VIEW_POSITION is given is either one
   itself (a battle's camera while moves are shown) or holds one at AIMED_VIEW (the battle's
   camera for its opening); at a change of scene there may be neither yet */
#define VIEW_CLASS 0x0059B064u

/* another camera, which the draw does not read, is aimed: r0 the camera, r1 the point it looks
   at (3 floats), more in r2, r3 and on the stack */
#define N60_CAMERA_AIM_ORIGINAL RECOMP_ORIGINAL(0x004621E4)
#define N60_CAMERA_AIM 0x004621E4u

/* that camera is handed to the renderer's cameras: r0 its holder, r1 the point it looks at,
   r2 a few settings the caller keeps on its stack */
#define N60_CAMERA_PUSH_ORIGINAL RECOMP_ORIGINAL(0x0045F614)
#define N60_CAMERA_PUSH 0x0045F614u

/* a 2D layout steps its animations, each slot's frame by the slot's speed: r0 the layout. most
   layouts do it in the update, from the places before LAYOUT_ANIMATE_IN_UPDATE_RETURNS (the
   update's list of layouts, and a battle's own), where the layout's panes and materials are
   then set from the frames: by a function of the class of what the layout keeps at
   LAYOUT_PANES, given that and the byte at LAYOUT_PANES_OPTION. a draw only draws what was set.
   the ones that draw the fades and wipes over everything step as they are drawn, from the
   places before LAYOUT_ANIMATE_IN_DRAW_RETURNS (two kinds of the fade's draw, N60_FADE_DRAW:
   the wipe after a warp and the iris at a door, and the diamonds before a trainer's battle),
   so once a draw */
#define N60_LAYOUT_ANIMATE 0x0014E1A0u
#define N60_LAYOUT_ANIMATE_ORIGINAL RECOMP_ORIGINAL(0x0014E1A0)
static const uint32_t LAYOUT_ANIMATE_IN_DRAW_RETURNS[] = { 0x0014C6CCu, 0x0014CAF4u };
static const uint32_t LAYOUT_ANIMATE_IN_UPDATE_RETURNS[] = { 0x0012A3E4u, 0x0035A6B4u };
#define LAYOUT_PANES 0x10u
#define LAYOUT_PANES_OPTION 0xB8u
#define PANES_SET_FROM_FRAMES 0x34u /* in the class's table of functions */
#define LAYOUT_SLOTS 0xA8u
#define LAYOUT_SLOT_COUNT 0xACu
#define LAYOUT_SLOT_BYTES 0x2Cu
#define LAYOUT_SLOT_ANIMATION 0x08u
#define LAYOUT_SLOT_SPEED 0x1Cu
#define LAYOUT_ANIMATION_FRAME 0x10u
/* a slot steps when these three bytes of it and a fourth are set */
static const uint32_t LAYOUT_SLOT_FLAGS[] = { 0u, 1u, 2u, 3u };
/* what a layout shows is a tree of panes, from the root pane that what it keeps at LAYOUT_PANES
   has. a pane has its place, which the layout's animations set, and the game's code may set
   by itself as well (a battle's module slides its HP bars in so, a few pixels a tick). the draw
   works a pane's matrix out from its place and keeps it, marked in the pane's flags, until the
   place is set again, which clears the mark: so the flags the extra draw leaves are put back
   with the place, or the game's own draw would show the halfway matrix */
#define PANES_ROOT 0x10u
#define PANE_LINK 0x04u        /* the pane's node in its parent's list of children: the next node first */
#define PANE_PARENT 0x0Cu
#define PANE_CHILDREN 0x14u    /* its own list of children: a node whose next is the first child's */
#define PANE_TRANSLATION 0x28u /* 3 floats */
#define PANE_FLAGS 0xB4u       /* a word */

/* a set of particles is moved on by the time its model's frame went on since the step before
   (frame less the frame before): r0 the set, r2 whether it keeps its particles twice over. what
   a particle has is in streams, one value a particle each: where it is, how it is turned and
   so on. a set that keeps them twice over has two copies of the streams a move changes; its
   move makes the other copy the current one, copies the old one into it and moves that on, so
   the old copy still has every particle as it was a tick ago. not one sent out since: the old
   copy has it as it was sent out, before its first move gave it its look (a flare on the title
   screen: there white, full size and showing, where the move has it not showing yet), so it
   is not anywhere a tick ago and is drawn as the tick has it; its time of birth says which
   those are. a move cannot be taken back or made again, and the game goes by what it leaves
   (an effect's end, which scripts wait for), so the move is the game's own, once a tick, and
   the scene worked out again leaves the sets alone. the halfway picture has each particle
   between the two copies instead, a midpoint like a model's place, not a move of half the
   time. a draw only notes where a set's streams are, and they are read after the draw is
   over, so the values cannot be put there for the draw and taken back after it: they go
   into the old copy, which nothing reads again and the next move writes over, and for the
   extra draw the words that say which copy is the current one name the old one */
#define N60_PARTICLES_MOVE 0x002D3C14u
#define N60_PARTICLES_MOVE_ORIGINAL RECOMP_ORIGINAL(0x002D3C14)
#define PARTICLES_MODEL 0x0Cu  /* the model whose frame the set goes by */
#define PARTICLES_STORE 0x4Cu  /* what holds the particles */
#define STORE_ALIVE 0xCCu      /* how many particles there are */
#define STORE_COPY 0xD0u       /* byte: which copy is the current one, 0 or 1 */
#define STORE_SHOWN 0x1ACu     /* what is drawn from; it is told the copy too, */
#define SHOWN_COPY 0x30u       /* in this byte */
#define STORE_COPY_INDEX 0x1BCu /* and the copy once more, as a word */
#define LIVE_STREAM 13u        /* which particles there are: not floats, and written anew by a move */
#define BIRTH_STREAM 10u       /* the model's frame each particle was sent out at: a float, one copy */
#define STORE_STREAMS 0xE4u    /* for each stream, where its two copies are (the same place twice when it has one) */
#define STORE_STREAM_BYTES 0x164u /* for each stream, the bytes a particle has in it */
#define STORE_LAST_PARTICLE 0x1A6u /* u16: how many particles there is room for, less one */
#define STREAMS 16
#define COPIES 2
#define FLOAT_BYTES 4u
#define MAX_PARTICLES 1024u    /* in a set; one with room for more is left as it is */

/* a fade over everything (to and from black or white, a wipe) goes on as it is drawn, once a
   draw: r0 the fade. it counts its draws, and a fade of colour works its colour out from the
   count, between the two it goes from and to; the colour of the count before is what is drawn */
#define N60_FADE_DRAW 0x0014CB18u
#define N60_FADE_DRAW_ORIGINAL RECOMP_ORIGINAL(0x0014CB18)
#define FADE_KIND 0x00u         /* byte */
#define FADE_DRAWS_WANTED 0x0Cu /* how many draws the fade takes */
#define FADE_DRAWS 0x10u        /* how many it has had */
#define FADE_FROM 0x14u         /* 4 floats */
#define FADE_TO 0x24u           /* 4 floats */
#define FADE_COLOUR 0x34u       /* 4 floats */
#define FADE_END 0x68u          /* past the last word a draw changes: its state and flags too */
#define FADE_CHANNELS 4
#define FADE_ALPHA 3            /* the channel of how much the colour covers */
#define FADE_STATE 0x48u        /* byte */
#define FADE_STATE_NOT_DRAWN 0u /* a draw shows nothing; in the others it shows its colour */
#define FADE_HIDDEN 0x65u       /* byte: when set, a draw shows nothing either */
/* byte: set by a fade's first draw when it has the screen captured (a fade that wants it, the X
   menu's into its entries); the draws after it draw that picture, with the first draw's colour
   on it already, under their own colour */
#define FADE_CAPTURED 0x47u
/* the states in which it goes on */
static const uint8_t FADE_STATES_RUNNING[] = { 1u, 3u };
/* the kinds that are a fade of colour; the others play a layout's animation */
static const uint8_t FADE_KINDS_OF_COLOUR[] = { 0u, 3u, 4u };

/* an animation goes on by its step and is evaluated: r0 the animation */
#define N60_ANIMATION_STEP 0x003977D8u
#define N60_ANIMATION_STEP_ORIGINAL RECOMP_ORIGINAL(0x003977D8)
#define ANIMATION_STATE 0x04u      /* what the evaluator takes in r0 */
#define ANIMATION_FRAME 0x18u      /* float */
#define ANIMATION_PREVIOUS 0x1Cu   /* float, the frame before the last evaluation */
#define ANIMATION_END 0x20u        /* float */
#define ANIMATION_STEP 0x24u       /* float */
#define ANIMATION_VALUES 0x2Cu     /* where the evaluator writes, its r1 */
/* the evaluator for animations shorter than 256 frames: r0 state, r1 values, r2 0, s0 the frame */
#define N60_ANIMATION_EVALUATE 0x00513E8Cu
#define ANIMATION_SHORT_END 256.0f
/* steps of half a frame or less go another way through the game's code, left alone here */
#define ANIMATION_WHOLE_STEP 0.5001f

/* the console's clock, which the game's waits for a refresh go by: its ticks to a refresh, and
   how much of a refresh the update and the extra picture's work may take together. past that
   the pass would miss its refresh and the game run a refresh late */
#define REFRESH_TICKS 4481500u
#define REFRESH_ROOM 0.9f

/* ---- limits and switches ------------------------------------------------------------------ */

#define N60_ENABLED 1u    /* draw on the update's refresh at all */
#define N60_MODELS 2u     /* models halfway */
#define N60_CAMERAS 4u    /* the points cameras are given, halfway */
#define N60_ANIMATION 8u  /* animations half a step back */
#define N60_ALWAYS 16u    /* draw the extra picture even when nothing moved (testing) */
#define N60_TEST_NO_SCENE_CALLS 32u  /* testing: the scene is not worked out again */
#define N60_TEST_NO_CAMERA_CALLS 64u /* testing: cameras are not aimed again */
#define N60_DRAW_STEP 128u           /* each of the two draws of a tick goes on by half a draw's step */
#define N60_STEPPERS 256u            /* scene animations half a step on */
#define N60_TEST_STAY 512u           /* testing: tick N is not put back after the halfway picture, to look at its state */
#define N60_PARTICLES 1024u          /* particles between their two copies */
#define N60_LAYOUTS 2048u            /* 2D layouts' animations half a step on */
#define N60_PANES 4096u              /* places of panes the game's code set by itself, halfway */
#define N60_NODE_FRAMES 8192u        /* node animations put at a frame outright, at the frame half a tick back */
#define N60_DEFAULT (N60_ENABLED | N60_MODELS | N60_CAMERAS | N60_DRAW_STEP | N60_STEPPERS | N60_PARTICLES | N60_LAYOUTS | N60_PANES | N60_NODE_FRAMES)
#define DRAW_STEP_WHOLE 1.0f
#define DRAW_STEP_HALF 0.5f

#define MAX_PLACES 1024
#define MAX_LAYOUT_FRAMES 512
#define MAX_LAYOUTS 64
#define MAX_PANES 4096 /* a power of two */
#define MAX_PANES_A_TICK 2048
#define MAX_AIMS 16
#define MAX_ANIMATIONS 256
#define MAX_KEPT 2048
#define MAX_PARTICLE_SETS 256
#define MAX_FADES 8
#define MAX_STEPPERS 8192
#define MAX_MATRICES 4096 /* a power of two */
#define MAX_SCENE_CALLS 32
#define MAX_VIEWS 16
#define MAX_NODE_FRAMES 16
#define MAX_CALLS (MAX_ANIMATIONS + 3 * MAX_AIMS + 2 * MAX_NODE_FRAMES + MAX_SCENE_CALLS + MAX_LAYOUTS)
#define STACK_ARGUMENTS 8
#define FLOAT_ARGUMENTS 16
#define BLOCK_WORDS 4
/* a move longer than this in one tick is a jump (a warp, a cut), shown as it is */
#define JUMP_DISTANCE 48.0f
/* how far a view's halfway place may be outside the box its two ticks span, past half the
   tick's move: a cutscene's camera animation bends its curve next to a cut, and half a frame
   there is a place in neither shot */
#define VIEW_REACH 1.0f

/* ---- records ------------------------------------------------------------------------------ */

typedef struct { float v[3]; } Vec3;

/* a guest call to make: where, its integer, stack and float arguments */
typedef struct {
    uint32_t function, r[4], stack[STACK_ARGUMENTS], vfp[FLOAT_ARGUMENTS];
    /* nonzero when r1 is to point at the frame's vector, which gets this value first */
    uint8_t aims;
    Vec3 aim;
    /* nonzero when r2 is to point at the frame's block, which gets these words first: what the
       caller had on its stack there */
    uint8_t has_block;
    uint32_t block[BLOCK_WORDS];
    /* for a call noted while the update ran: the first word of the object it works on then, its class */
    uint32_t object_class;
} Call;

/* a vector the game sets every tick and works matrices out from, a model's translation or a
   camera's eye: where it is, the switch it goes halfway by, and its value a tick ago and now */
typedef struct { uint32_t at, tick; Vec3 before, now; uint8_t moved; } Place;
/* a point the update handed to an object by a call, the last time in the tick: the call, the
   point a tick ago and now, and a call that follows it with the same point when pushes is set */
typedef struct { Call call, push; uint32_t tick; Vec3 before, now; uint8_t moved, pushes; } Aim;
/* a node animation the update put at a frame outright: the call, the frame a tick ago and now,
   and how often the tick put it (once is the only case its frame before can be made again) */
typedef struct { Call call; uint32_t tick; float before, now; uint8_t calls, moved; } NodeFrame;
typedef struct { uint32_t animation; float before, step; } Animation;
/* a matrix the update wrote outright for the draw to read, a bone's: where, and what it was a
   tick ago and is now */
typedef struct { uint32_t at, tick; float before[MATRIX_FLOATS], now[MATRIX_FLOATS]; uint8_t moved; } Matrix;
/* a fade: where, and the colour the game's own draw last showed of it, in which tick, whether
   it was running then, whether it showed anything (one that did not may have kept a colour it
   does not show), and whether the screen was captured for it before that draw */
typedef struct { uint32_t at, tick; float colour[FADE_CHANNELS]; uint8_t ran, shown, captured; } Fade;
/* an override entered: its function, and the arguments, stack and link it was entered with */
typedef struct { uint32_t function, r[4], stack, link; } Entered;
/* a word the extra draw changed that the game's own draw is to find as it was */
typedef struct { uint32_t at, word; } Kept;
/* a set of particles the update moved: its store, where the store's streams were then, and the
   model's frame it was moved on from (a particle born after it was sent out since) */
typedef struct { uint32_t set, store, streams[STREAMS][COPIES]; float moved_from; } MovedSet;
/* the frame of a layout's animation that the update stepped: where it is, what it was before,
   how far the update's steps were to take it, whether that is where it was left (it is not
   when the animation came to its end or started over: no halfway then), and its layout */
typedef struct {
    uint32_t frame_at;
    float before, step;
    uint8_t plain;
    uint32_t layout;
    /* what set the layout's panes from its frames in the update: the call is made again only
       while the layout still has these (it may have been closed since, later in the tick) */
    Call set_panes;
} LayoutFrame;

/* a frame the update stepped: where it and its step are, and what they were before the step */
typedef struct {
    uint32_t frame_at, step_at;
    float before, step;
    /* for a frame that is evaluated before it is stepped: where the frame it is evaluated at is
       kept, and what was there before the update; else 0 */
    uint32_t evaluated_at;
    float evaluated;
    /* for a frame that may be read before and after its step in the same pass: it is set back by
       what the picture is short of the tick, and stepped by the whole step */
    uint8_t read_around;
    /* set after the update when it left the frame one step on and nothing else touched it: only
       then can the step be taken again from where it was */
    uint8_t plain;
    /* while the scene is worked out again: the pass has come to it, as the update did once */
    uint8_t met;
} Stepper;

static struct {
    uint32_t flags, tick;
    uint8_t recording;
    /* while the scene is worked out again: how much of the tick's move it is to show, else 0 */
    float part;
    /* the tick whose halfway picture was drawn, and whether the draw under way is one of the two
       of such a tick: what a draw steps by itself then goes half a step in each */
    uint32_t drawn_tick;
    uint8_t half_draw;
    /* whether that draw is the extra one, and the words to put back after it */
    uint8_t extra_draw;
    Kept kept[MAX_KEPT];
    int kept_count;
    /* by the console's clock: when the pass began, when its update was done, and what the
       extra picture's work took the last time */
    uint64_t pass_began, update_done, extra_cost;
    Fade fades[MAX_FADES];
    /* the sets of particles this tick's update moved that keep two copies and have particles
       (they are a reason for a halfway picture), and for the log all it moved */
    MovedSet moved_sets[MAX_PARTICLE_SETS];
    int moved_set_count, particle_count;
    /* for the log: values of particles put between their two copies */
    int particle_values;
    int fade_count;
    /* the last tick in whose own draw a fade was going on */
    uint32_t fading_tick;
    /* for the log: things away from their place in the halfway picture, and models placed */
    int away, placed;
    Place places[MAX_PLACES];
    int place_count;
    Aim aims[MAX_AIMS];
    int aim_count;
    NodeFrame node_frames[MAX_NODE_FRAMES];
    int node_frame_count;
    Animation animations[MAX_ANIMATIONS];
    int animation_count;
    /* found by where they are: the slot the address gives, or the next free one after it */
    Matrix matrices[MAX_MATRICES];
    int matrix_count;
    Stepper steppers[MAX_STEPPERS];
    int stepper_count;
    /* while the scene is worked out again: the next of them it should come to */
    int stepper_next;
    /* for the log: frames such a pass came to that the update had not stepped, or not as often */
    int strays;
    /* the frames of layouts' animations that the update stepped, which are put halfway for the
       halfway picture, and back */
    LayoutFrame layout_frames[MAX_LAYOUT_FRAMES];
    int layout_frame_count;
    /* the layouts the update animated this tick, with what each kept at LAYOUT_PANES then */
    uint32_t layouts[MAX_LAYOUTS], layout_panes[MAX_LAYOUTS];
    int layout_count;
    /* the places of those layouts' panes, found by where they are like the matrices, and for
       the log how many moved this tick */
    Place panes[MAX_PANES];
    int pane_count, panes_moved;
    /* frames stepped this tick that found no room: the halfway picture is left out then, since
       working the scene out again would step them once more */
    int steppers_missed;
    Call scene_calls[MAX_SCENE_CALLS];
    int scene_call_count;
    /* the places of the views the update worked out from their place, a tick ago and now */
    Place views[MAX_VIEWS];
    int view_count;
    /* the guest calls of the step under way */
    Call calls[MAX_CALLS];
    int call_count;
    /* the last entry of an override whose function the host stopped before its first instruction */
    Entered unbegun;
} n60 = { .flags = ~0u };

/* the record on the guest stack while the steps run, above the room for a call's stack arguments */
enum {
    FRAME_MAGIC, FRAME_STEP, FRAME_NEXT_CALL, FRAME_TICK, FRAME_LINK, FRAME_LOOP, FRAME_RESULT, FRAME_UPDATED,
    FRAME_AIM, FRAME_BLOCK = FRAME_AIM + 3, FRAME_WORDS = FRAME_BLOCK + BLOCK_WORDS
};
#define FRAME_OFFSET (4u * STACK_ARGUMENTS)
#define FRAME_BYTES (FRAME_OFFSET + 4u * FRAME_WORDS)
#define FRAME_MAGIC_VALUE 0x4E363046u /* "F06N" */
enum { STEP_HALFWAY = 1, STEP_DRAW, STEP_BACK, STEP_DONE };

/* ---- guest memory ------------------------------------------------------------------------- */

static float n60_float(uint32_t bits) { float value; memcpy(&value, &bits, 4); return value; }
static uint32_t n60_bits(float value) { uint32_t bits; memcpy(&bits, &value, 4); return bits; }
static float n60_read_float(Context *ctx, uint32_t address) { return n60_float(mem_read32(ctx, address)); }
static void n60_write_float(Context *ctx, uint32_t address, float value) { mem_write32(ctx, address, n60_bits(value)); }

static Vec3 n60_read_vec(Context *ctx, uint32_t address) {
    Vec3 value;
    for (int i = 0; i < 3; i++) value.v[i] = n60_read_float(ctx, address + 4u * (uint32_t)i);
    return value;
}
static void n60_write_vec(Context *ctx, uint32_t address, Vec3 value) {
    for (int i = 0; i < 3; i++) n60_write_float(ctx, address + 4u * (uint32_t)i, value.v[i]);
}
/* part of the way from before to now, now itself for the whole way */
static float n60_between(float before, float now, float part) { return part == 1.0f ? now : before + part * (now - before); }
static Vec3 n60_between_vec(Vec3 before, Vec3 now, float part) {
    Vec3 value;
    for (int i = 0; i < 3; i++) value.v[i] = n60_between(before.v[i], now.v[i], part);
    return value;
}
/* whether a thing went from before to now in one tick's move, neither still nor a jump */
static int n60_moved(Vec3 before, Vec3 now) {
    float far = 0.0f;
    for (int i = 0; i < 3; i++) {
        float d = now.v[i] - before.v[i];
        if (!(d == d)) return 0;
        if (d < 0.0f) d = -d;
        if (d > far) far = d;
    }
    return far > 0.0f && far < JUMP_DISTANCE;
}

static uint32_t n60_frame(Context *ctx) { return ctx->r[13] + FRAME_OFFSET; }
static uint32_t n60_frame_get(Context *ctx, int word) { return mem_read32(ctx, n60_frame(ctx) + 4u * (uint32_t)word); }
static void n60_frame_set(Context *ctx, int word, uint32_t value) { mem_write32(ctx, n60_frame(ctx) + 4u * (uint32_t)word, value); }

static uint32_t n60_flags(void) {
    if (n60.flags == ~0u) {
        const char *given = getenv("ORAS_NATIVE60");
        n60.flags = given ? (uint32_t)strtoul(given, NULL, 0) : N60_DEFAULT;
    }
    return n60.flags;
}

/* how much of the tick's move the halfway picture shows: half, or for testing what
   ORAS_NATIVE60_PART says (1 makes it tick N itself, to compare with a 30 fps run) */
static float n60_halfway_part(void) {
    static float part = 0.0f;
    if (part == 0.0f) {
        const char *given = getenv("ORAS_NATIVE60_PART");
        part = given ? (float)atof(given) : 0.5f;
    }
    return part;
}

/* a line of the log: logcat on Android, where stderr goes nowhere (liblog is looked up, not
   linked), stderr elsewhere */
#if __has_include(<dlfcn.h>)
#include <dlfcn.h>
#endif
static void n60_print(const char *format, ...) {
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
        print(4 /* ANDROID_LOG_INFO */, "native60", "%s", line);
        return;
    }
#endif
    fprintf(stderr, "%s\n", line);
}

/* testing: what a tick noted, for the first ticks ORAS_NATIVE60_LOG asks for */
static void n60_log_tick(void) {
    static int left = -1;
    if (left < 0) {
        const char *given = getenv("ORAS_NATIVE60_LOG");
        left = given ? atoi(given) : 0;
    }
    if (left == 0) return;
    left--;
    n60_print("native60: tick %u, %d places, %d aims, %d animations, %d steppers (%d missed, %d strays), %d particle sets (%d with two copies, %d values between), %d layout frames, %d layouts (%d panes moved), %d scene calls, %d away; update %llu ticks, extra picture %llu (%s)",
        n60.tick, n60.place_count, n60.aim_count, n60.animation_count, n60.stepper_count, n60.steppers_missed, n60.strays, n60.particle_count, n60.moved_set_count, n60.particle_values, n60.layout_frame_count, n60.layout_count, n60.panes_moved, n60.scene_call_count, n60.away,
        (unsigned long long)(n60.update_done - n60.pass_began), (unsigned long long)n60.extra_cost, n60.drawn_tick == n60.tick ? "drawn" : "left out");
    n60_print("native60:   %d places put over both passes", n60.placed);
    for (int i = 0; i < n60.aim_count; i++) {
        const Aim *seen = &n60.aims[i];
        n60_print("native60:   aim %08X(%08X) tick %u moved %d pushes %d, %g %g %g -> %g %g %g", seen->call.function, seen->call.r[0], seen->tick, seen->moved, seen->pushes,
            seen->before.v[0], seen->before.v[1], seen->before.v[2], seen->now.v[0], seen->now.v[1], seen->now.v[2]);
    }
    for (int i = 0; i < n60.node_frame_count; i++) {
        const NodeFrame *seen = &n60.node_frames[i];
        if (seen->tick == n60.tick)
            n60_print("native60:   node animation %08X put %d times, moved %d, %g -> %g", seen->call.r[0], seen->calls, seen->moved, seen->before, seen->now);
    }
    for (int i = 0; i < n60.scene_call_count; i++)
        n60_print("native60:   scene call %08X(%08X, %08X, %08X, %08X)", n60.scene_calls[i].function, n60.scene_calls[i].r[0], n60.scene_calls[i].r[1], n60.scene_calls[i].r[2], n60.scene_calls[i].r[3]);
    for (int i = 0; i < n60.stepper_count && i < 24; i++)
        n60_print("native60:   stepper %08X before %g step %g", n60.steppers[i].frame_at, n60.steppers[i].before, n60.steppers[i].step);
}

/* ---- an override the host enters twice ---------------------------------------------------- */

/* the generated code stops a function before its first instruction when the thread's time is up
   right there, and the host comes back by the function's address, which is the override's: one
   call of the game's then runs the override twice. what an override notes or changes must
   happen once, or a scene call is noted twice and the scene worked out once too often, or a
   frame set back twice. so every override but the main loop's begins with N60_ONCE and runs its
   function with N60_RUN, which keeps such a stop for the entry that follows it. (the main loop's
   is left out: the calls made from it come back to its address, and a stop there looks the same.) */

/* what the override of function is being entered with, or was when its function has not begun */
static Entered n60_entry(const Context *ctx, uint32_t function) {
    Entered entered = { .function = function, .stack = ctx->r[13], .link = ctx->r[14] };
    memcpy(entered.r, ctx->r, sizeof entered.r);
    return entered;
}

/* after an override's function was run: keeps the entry when it stopped at its own address */
static uint32_t n60_ran(Context *ctx, uint32_t function, uint32_t result) {
    if (result == RECOMP_STOPPED && ctx->r[15] == function) n60.unbegun = n60_entry(ctx, function);
    return result;
}

/* whether this entry of the function's override is the second for one call. a stop is kept for
   the next entry only: the host may go on with the function without coming through here (the
   interpreter takes its first instructions when little time is left), and the entry after that
   is another call */
static int n60_entered_again(const Context *ctx, uint32_t function) {
    Entered entered = n60_entry(ctx, function);
    int again = memcmp(&entered, &n60.unbegun, sizeof entered) == 0;
    n60.unbegun.function = 0;
    return again;
}

/* name is what N60_<name> and N60_<name>_ORIGINAL are called by. N60_ONCE says N60_RUN's line
   over again: handed on to N60_RUN, a name that is a macro by itself (ANIMATION_STEP) would be
   put in place of before it is joined */
#define N60_RUN(name) return n60_ran(ctx, N60_##name, N60_##name##_ORIGINAL(ctx))
#define N60_ONCE(name) if (n60_entered_again(ctx, N60_##name)) return n60_ran(ctx, N60_##name, N60_##name##_ORIGINAL(ctx))

/* ---- what the update did, noted as it runs ------------------------------------------------ */

/* the object a noted call works on: the camera for the view update, whose r0 is only a part of it */
static uint32_t n60_call_object(const Call *call) {
    return call->function == N60_VIEW_UPDATE ? call->r[1] : call->r[0];
}

static Call n60_call_here(Context *ctx, uint32_t function) {
    Call call = { .function = function };
    memcpy(call.r, ctx->r, sizeof call.r);
    call.object_class = mem_read32(ctx, n60_call_object(&call));
    for (int i = 0; i < STACK_ARGUMENTS; i++) call.stack[i] = mem_read32(ctx, ctx->r[13] + 4u * (uint32_t)i);
    memcpy(call.vfp, ctx->vfp, sizeof call.vfp);
    return call;
}

/* at the start of a function that works matrices out from a vector the game sets every tick.
   while the update runs, the vector is noted; while the scene is worked out again, it is put
   where that picture has it (here, since what leads up to the function may have put it back
   where the update had it) */
static void n60_place_seen(Context *ctx, uint32_t at) {
    int index = 0;
    while (index < n60.place_count && n60.places[index].at != at) index++;
    if (n60.part != 0.0f && index < n60.place_count) {
        const Place *seen = &n60.places[index];
        if (seen->tick == n60.tick && seen->moved) {
            n60_write_vec(ctx, at, n60_between_vec(seen->before, seen->now, n60.part));
            n60.placed++;
        }
    }
    if (!n60.recording) return;
    /* a full table starts over: its places are a tick without a halfway picture */
    if (index == MAX_PLACES) index = n60.place_count = 0;
    if (index == n60.place_count) n60.places[n60.place_count++] = (Place){ .at = at };
    Place *seen = &n60.places[index];
    /* the scene may come to a model more than once in an update: the first time has it */
    if (seen->tick == n60.tick) return;
    /* its value a tick ago is only known when the tick before noted it too */
    seen->before = seen->tick + 1 == n60.tick ? seen->now : n60_read_vec(ctx, at);
    seen->moved = 0;
    seen->tick = n60.tick;
}

RECOMP_OVERRIDE(0x00380E20) {
    N60_ONCE(MODEL_WORLD);
    n60_place_seen(ctx, ctx->r[0] + MODEL_TRANSLATION);
    N60_RUN(MODEL_WORLD);
}

static void n60_note_scene_call(Context *ctx, uint32_t function) {
    if (n60.recording && n60.scene_call_count < MAX_SCENE_CALLS) n60.scene_calls[n60.scene_call_count++] = n60_call_here(ctx, function);
}

RECOMP_OVERRIDE(0x00363F40) {
    N60_ONCE(VIEW_UPDATE);
    n60_note_scene_call(ctx, N60_VIEW_UPDATE);
    N60_RUN(VIEW_UPDATE);
}

RECOMP_OVERRIDE(0x003609A8) {
    N60_ONCE(VIEW_MATRICES);
    n60_note_scene_call(ctx, N60_VIEW_MATRICES);
    N60_RUN(VIEW_MATRICES);
}

RECOMP_OVERRIDE(0x0037BE74) {
    N60_ONCE(SCENE_GROUP);
    n60_note_scene_call(ctx, N60_SCENE_GROUP);
    N60_RUN(SCENE_GROUP);
}

RECOMP_OVERRIDE(0x00376950) {
    N60_ONCE(SCENE_VIEW);
    n60_note_scene_call(ctx, N60_SCENE_VIEW);
    N60_RUN(SCENE_VIEW);
}

/* a camera's view may be worked out many times in an update (a cutscene's passes do it six
   times a tick): only the last time is kept, in its place in the update's order */
RECOMP_OVERRIDE(0x003609A0) {
    N60_ONCE(VIEW_FROM_PLACE);
    if (n60.recording) {
        int at = 0;
        while (at < n60.scene_call_count && (n60.scene_calls[at].function != N60_VIEW_FROM_PLACE || n60.scene_calls[at].r[0] != ctx->r[0])) at++;
        if (at < n60.scene_call_count) {
            memmove(&n60.scene_calls[at], &n60.scene_calls[at + 1], sizeof n60.scene_calls[0] * (size_t)(n60.scene_call_count - at - 1));
            n60.scene_call_count--;
        }
        n60_note_scene_call(ctx, N60_VIEW_FROM_PLACE);
    }
    N60_RUN(VIEW_FROM_PLACE);
}

/* at a frame the scene is about to step by its step. while the update runs it is noted. while
   the scene is worked out again, a frame that was noted and found plain has been set up for the
   step already (n60_place); any other is set back by its step, so that the step leaves it where
   the update did: one the game started or changed after the scene had stepped it, or one this
   tick did not note */
static void n60_stepper_seen(Context *ctx, uint32_t frame_at, uint32_t step_at, uint32_t evaluated_at, uint8_t read_around) {
    float step = n60_read_float(ctx, step_at);
    if (!n60.recording) {
        if (n60.part == 0.0f) return;
        /* the scene comes to them in the order it did in the update, and to each as often */
        int at = n60.stepper_next;
        if (at >= n60.stepper_count || n60.steppers[at].frame_at != frame_at || n60.steppers[at].met)
            for (at = 0; at < n60.stepper_count && (n60.steppers[at].frame_at != frame_at || n60.steppers[at].met); at++) {}
        if (at < n60.stepper_count) {
            n60.stepper_next = at + 1;
            n60.steppers[at].met = 1;
        } else n60.strays++;
        /* a step the update's scene pass did not take (a battle steps most of its animations
           itself), or not from a place it can be taken from again, is taken from a step back,
           and leaves the frame where it was */
        if (at == n60.stepper_count || !n60.steppers[at].plain) n60_write_float(ctx, frame_at, n60_read_float(ctx, frame_at) - step);
        return;
    }
    /* one that stands still is the same in every picture */
    if (step == 0.0f) return;
    if (n60.stepper_count == MAX_STEPPERS) {
        n60.steppers_missed++;
        return;
    }
    n60.steppers[n60.stepper_count++] = (Stepper){
        .frame_at = frame_at, .step_at = step_at, .before = n60_read_float(ctx, frame_at), .step = step,
        .evaluated_at = evaluated_at, .evaluated = evaluated_at ? n60_read_float(ctx, evaluated_at) : 0.0f, .read_around = read_around,
    };
}

RECOMP_OVERRIDE(0x002EDDD8) {
    N60_ONCE(GROUP_ANIMATE);
    if (n60.recording || n60.part != 0.0f) {
        for (int list = 0; list < GROUP_STEPPER_LISTS; list++) {
            uint32_t at = mem_read32(ctx, ctx->r[1] + GROUP_STEPPERS[list].list), end = mem_read32(ctx, ctx->r[1] + GROUP_STEPPERS[list].list + 4u);
            for (; at != end; at += 4u) {
                uint32_t object = mem_read32(ctx, at);
                n60_stepper_seen(ctx, object + GROUP_STEPPERS[list].frame, object + GROUP_STEPPERS[list].step, 0, 0);
            }
        }
    }
    N60_RUN(GROUP_ANIMATE);
}

/* where a store's streams are */
static void n60_streams(Context *ctx, uint32_t store, uint32_t streams[STREAMS][COPIES]) {
    for (uint32_t s = 0; s < STREAMS; s++)
        for (uint32_t c = 0; c < COPIES; c++) streams[s][c] = mem_read32(ctx, store + STORE_STREAMS + FLOAT_BYTES * (COPIES * s + c));
}

RECOMP_OVERRIDE(0x002D3C14) {
    N60_ONCE(PARTICLES_MOVE);
    if (!n60.recording) {
        if (n60.part != 0.0f) RETURN_TO(ctx->r[14]);
        N60_RUN(PARTICLES_MOVE);
    }
    uint32_t set = ctx->r[0], model = mem_read32(ctx, set + PARTICLES_MODEL), store = mem_read32(ctx, set + PARTICLES_STORE);
    n60.particle_count++;
    int moves = n60_read_float(ctx, model + PARTICLE_MODEL_FRAME) > n60_read_float(ctx, model + PARTICLE_MODEL_FRAME_BEFORE);
    if ((n60_flags() & N60_PARTICLES) && ctx->r[2] != 0 && moves && mem_read32(ctx, store + STORE_ALIVE) != 0 && n60.moved_set_count < MAX_PARTICLE_SETS) {
        MovedSet *seen = &n60.moved_sets[n60.moved_set_count++];
        seen->set = set;
        seen->store = store;
        seen->moved_from = n60_read_float(ctx, model + PARTICLE_MODEL_FRAME_BEFORE);
        n60_streams(ctx, store, seen->streams);
    }
    N60_RUN(PARTICLES_MOVE);
}

RECOMP_OVERRIDE(0x002E957C) {
    N60_ONCE(NODE_ANIMATE);
    if (n60.recording || n60.part != 0.0f) n60_stepper_seen(ctx, ctx->r[0] + NODE_ANIMATION_FRAME, ctx->r[0] + NODE_ANIMATION_STEP, 0, 1);
    N60_RUN(NODE_ANIMATE);
}

static void n60_slots_seen(Context *ctx, uint32_t slots) {
    if (!slots || !(n60.recording || n60.part != 0.0f)) return;
    uint32_t array = mem_read32(ctx, slots + SLOTS_ARRAY);
    int32_t count = (int32_t)mem_read32(ctx, slots + SLOTS_COUNT);
    for (int32_t i = 0; i < count; i++) {
        uint32_t slot = mem_read32(ctx, array + 4u * (uint32_t)i);
        if (slot && mem_read32(ctx, slot + SLOT_ANIMATION)) n60_stepper_seen(ctx, slot + SLOT_FRAME, slot + SLOT_STEP, slot + SLOT_EVALUATED, 0);
    }
}

RECOMP_OVERRIDE(0x003813E8) {
    N60_ONCE(SLOTS_ANIMATE);
    n60_slots_seen(ctx, mem_read32(ctx, ctx->r[0] + MODEL_SLOTS));
    N60_RUN(SLOTS_ANIMATE);
}

/* whether a matrix turned by a quarter turn or more between two ticks: one of its axes points at
   a right angle or more from where it pointed. halfway between two such matrices, element by
   element, is no turn at all but a matrix that shrinks the model towards nothing (found in X, whose
   player turns round in one tick: the in-between picture had no player), so that is a jump too */
static int n60_turned_a_quarter(const float before[MATRIX_FLOATS], const float now[MATRIX_FLOATS]) {
    for (int axis = 0; axis < 3; axis++) {
        float along = 0.0f;
        for (int row = 0; row < 3; row++) along += before[4 * row + axis] * now[4 * row + axis];
        if (along <= 0.0f) return 1;
    }
    return 0;
}

/* notes a matrix the update is writing outright at a place the draw reads, from the copy of it
   at source */
static void n60_matrix_seen(Context *ctx, uint32_t at, uint32_t source) {
    /* a table three quarters full starts over: its matrices are a tick without a halfway picture */
    if (4 * n60.matrix_count >= 3 * MAX_MATRICES) {
        memset(n60.matrices, 0, sizeof n60.matrices);
        n60.matrix_count = 0;
    }
    uint32_t slot = (at / MATRIX_BYTES) & (MAX_MATRICES - 1);
    while (n60.matrices[slot].at && n60.matrices[slot].at != at) slot = (slot + 1) & (MAX_MATRICES - 1);
    Matrix *seen = &n60.matrices[slot];
    if (!seen->at) {
        seen->at = at;
        n60.matrix_count++;
    }
    float now[MATRIX_FLOATS];
    for (int i = 0; i < MATRIX_FLOATS; i++) now[i] = n60_read_float(ctx, source + 4u * (uint32_t)i);
    /* what it was a tick ago is only known when the tick before noted it too */
    if (seen->tick != n60.tick) memcpy(seen->before, seen->tick + 1 == n60.tick ? seen->now : now, sizeof now);
    memcpy(seen->now, now, sizeof now);
    Vec3 was, is;
    for (int i = 0; i < 3; i++) {
        was.v[i] = seen->before[MATRIX_TRANSLATION[i]];
        is.v[i] = seen->now[MATRIX_TRANSLATION[i]];
    }
    /* turned or moved, and not by a jump */
    seen->moved = (uint8_t)(memcmp(seen->before, seen->now, sizeof now) != 0 && (n60_moved(was, is) || memcmp(&was, &is, sizeof was) == 0)
        && !n60_turned_a_quarter(seen->before, seen->now));
    seen->tick = n60.tick;
}

RECOMP_OVERRIDE(0x00382508) {
    N60_ONCE(BONE_PLACE);
    if (n60.recording && (int32_t)ctx->r[1] >= 0)
        n60_matrix_seen(ctx, mem_read32(ctx, ctx->r[0] + MODEL_BONE_MATRICES) + MATRIX_BYTES * ctx->r[1], ctx->r[2]);
    N60_RUN(BONE_PLACE);
}

RECOMP_OVERRIDE(0x004A0144) {
    N60_ONCE(MATRIX_COPY);
    if (n60.recording && ctx->r[14] >= CHARACTER_BONES_FIRST_RETURN && ctx->r[14] <= CHARACTER_BONES_LAST_RETURN)
        n60_matrix_seen(ctx, ctx->r[1], ctx->r[0]);
    N60_RUN(MATRIX_COPY);
}

/* at the start of a function that hands an object (r0) a point (r1): notes the call and the
   point, the last of the tick taking the place of earlier ones, while the update runs */
static void n60_aim_seen(Context *ctx, uint32_t function) {
    if (!n60.recording) return;
    int at = 0;
    while (at < n60.aim_count && (n60.aims[at].call.function != function || n60.aims[at].call.r[0] != ctx->r[0])) at++;
    if (at == MAX_AIMS) {
        /* full: a camera not aimed in this tick or the one before has nothing left worth keeping */
        for (at = 0; at < MAX_AIMS && n60.aims[at].tick + 1 >= n60.tick; at++) {}
        if (at == MAX_AIMS) return;
        n60.aims[at] = (Aim){ .tick = 0 };
    } else if (at == n60.aim_count) n60.aims[n60.aim_count++] = (Aim){ .tick = 0 };
    Aim *seen = &n60.aims[at];
    Vec3 point = n60_read_vec(ctx, ctx->r[1]);
    /* the point a tick ago is only known when the tick before noted the call too */
    if (seen->tick != n60.tick) seen->before = seen->tick + 1 == n60.tick ? seen->now : point;
    seen->now = point;
    seen->moved = (uint8_t)n60_moved(seen->before, seen->now);
    seen->tick = n60.tick;
    seen->call = n60_call_here(ctx, function);
    seen->call.aims = 1;
    seen->pushes = 0;
}

/* at the start of the function that puts a node's animation at a frame: notes the call and the
   frame, the last of the tick taking the place of earlier ones, while the update runs */
RECOMP_OVERRIDE(0x0038945C) {
    N60_ONCE(NODE_ANIMATION_AT);
    if (n60.recording) {
        int at = 0;
        while (at < n60.node_frame_count && n60.node_frames[at].call.r[0] != ctx->r[0]) at++;
        if (at == MAX_NODE_FRAMES) {
            /* full: one not put in this tick or the one before has nothing left worth keeping */
            for (at = 0; at < MAX_NODE_FRAMES && n60.node_frames[at].tick + 1 >= n60.tick; at++) {}
            if (at < MAX_NODE_FRAMES) n60.node_frames[at] = (NodeFrame){ .tick = 0 };
        } else if (at == n60.node_frame_count) n60.node_frames[n60.node_frame_count++] = (NodeFrame){ .tick = 0 };
        if (at < MAX_NODE_FRAMES) {
            NodeFrame *seen = &n60.node_frames[at];
            float frame = n60_float(ctx->vfp[0]);
            if (seen->tick != n60.tick) {
                /* the frame a tick ago is only known when the tick before put it too */
                seen->before = seen->tick != 0 && seen->tick + 1 == n60.tick ? seen->now : frame;
                seen->calls = 0;
            }
            seen->now = frame;
            seen->calls++;
            seen->tick = n60.tick;
            seen->call = n60_call_here(ctx, N60_NODE_ANIMATION_AT);
        }
    }
    N60_RUN(NODE_ANIMATION_AT);
}

/* ---- what a draw changes by itself ----------------------------------------------------------- */

static int n60_keeps(int words) { return n60.extra_draw && n60.kept_count + words <= MAX_KEPT; }

static void n60_keep(Context *ctx, uint32_t at) {
    n60.kept[n60.kept_count++] = (Kept){ .at = at, .word = mem_read32(ctx, at) };
}

/* a byte is another for the extra draw */
static void n60_keep_byte(Context *ctx, uint32_t at, uint8_t value) {
    n60_keep(ctx, at & ~3u);
    mem_write8(ctx, at, value);
}

/* before the extra draw: in the sets the update moved, the old copy of every stream of floats
   that has two is put part of the way to the current one's values, its list of the particles
   there are is made the current one's, and the draw is given the old copy for the current
   one; where the set is still as the move left it (it may be gone by the end of its update) */
static void n60_place_particles(Context *ctx, float part) {
    for (int i = 0; i < n60.moved_set_count; i++) {
        const MovedSet *seen = &n60.moved_sets[i];
        uint32_t streams[STREAMS][COPIES], store = seen->store;
        if (mem_read32(ctx, seen->set + PARTICLES_STORE) != store) continue;
        n60_streams(ctx, store, streams);
        if (memcmp(streams, seen->streams, sizeof streams) != 0) continue;
        uint32_t current = mem_read8(ctx, store + STORE_COPY) != 0, particles = mem_read16(ctx, store + STORE_LAST_PARTICLE) + 1u;
        if (particles > MAX_PARTICLES || mem_read32(ctx, store + STORE_COPY_INDEX) != current || !n60_keeps(3)) continue;
        /* the particles sent out since the move before, which are drawn as they are now */
        static uint8_t sent_out[MAX_PARTICLES];
        uint32_t births = streams[BIRTH_STREAM][current];
        int has_births = births && mem_read32(ctx, store + STORE_STREAM_BYTES + FLOAT_BYTES * BIRTH_STREAM) == FLOAT_BYTES;
        for (uint32_t p = 0; p < particles; p++)
            sent_out[p] = (uint8_t)(has_births && n60_read_float(ctx, births + FLOAT_BYTES * p) > seen->moved_from);
        for (uint32_t s = 0; s < STREAMS; s++) {
            uint32_t now = streams[s][current], before = streams[s][!current];
            uint32_t bytes = mem_read32(ctx, store + STORE_STREAM_BYTES + FLOAT_BYTES * s);
            if (now == before || !now || !before || bytes == 0) continue;
            int floats = s != LIVE_STREAM && bytes % FLOAT_BYTES == 0;
            for (uint32_t at = 0; at < particles * bytes; at += floats ? FLOAT_BYTES : 1u) {
                if (!floats) {
                    mem_write8(ctx, before + at, mem_read8(ctx, now + at));
                    continue;
                }
                float is = n60_read_float(ctx, now + at), was = n60_read_float(ctx, before + at);
                n60_write_float(ctx, before + at, is != is || was != was || sent_out[at / bytes] ? is : n60_between(was, is, part));
                n60.particle_values++;
            }
        }
        n60_keep_byte(ctx, store + STORE_COPY, (uint8_t)!current);
        n60_keep_byte(ctx, mem_read32(ctx, store + STORE_SHOWN) + SHOWN_COPY, (uint8_t)!current);
        n60_keep(ctx, store + STORE_COPY_INDEX);
        mem_write32(ctx, store + STORE_COPY_INDEX, !current);
    }
}

/* after the extra draw: what it changed is as before it, the last change first */
static void n60_put_back(Context *ctx) {
    while (n60.kept_count > 0) {
        const Kept *kept = &n60.kept[--n60.kept_count];
        mem_write32(ctx, kept->at, kept->word);
    }
    n60.extra_draw = 0;
}

static int n60_fade_is(Context *ctx, uint32_t fade, uint32_t byte_at, const uint8_t *among, size_t count) {
    uint8_t value = mem_read8(ctx, fade + byte_at);
    for (size_t i = 0; i < count; i++)
        if (value == among[i]) return 1;
    return 0;
}

static int n60_fade_runs(Context *ctx, uint32_t fade) {
    return n60_fade_is(ctx, fade, FADE_STATE, FADE_STATES_RUNNING, sizeof FADE_STATES_RUNNING) && mem_read32(ctx, fade + FADE_DRAWS_WANTED) != 0;
}

/* the colour a draw of the fade now shows: the game's own sum when it runs, else the one it has */
static void n60_fade_colour(Context *ctx, uint32_t fade, float *colour) {
    int runs = n60_fade_runs(ctx, fade);
    float along = runs ? (float)(mem_read32(ctx, fade + FADE_DRAWS) + 1u) / (float)mem_read32(ctx, fade + FADE_DRAWS_WANTED) : 0.0f;
    for (int i = 0; i < FADE_CHANNELS; i++) {
        uint32_t channel = 4u * (uint32_t)i;
        float from = n60_read_float(ctx, fade + FADE_FROM + channel), to = n60_read_float(ctx, fade + FADE_TO + channel);
        colour[i] = runs ? from + (to - from) * along : n60_read_float(ctx, fade + FADE_COLOUR + channel);
    }
}

/* the record of a fade, a new one when it has none; when there is no room it takes the one drawn
   longest ago, and NULL when all were drawn in this tick or the one before */
static Fade *n60_fade(uint32_t at) {
    for (int i = 0; i < n60.fade_count; i++)
        if (n60.fades[i].at == at) return &n60.fades[i];
    Fade *fade;
    if (n60.fade_count < MAX_FADES) fade = &n60.fades[n60.fade_count++];
    else {
        fade = &n60.fades[0];
        for (int i = 1; i < MAX_FADES; i++)
            if (n60.fades[i].tick < fade->tick) fade = &n60.fades[i];
        if (fade->tick + 1 >= n60.tick) return NULL;
    }
    *fade = (Fade){ .at = at };
    return fade;
}

/* whether a fade went on in the game's own draw of the tick before: the extra picture then shows
   it part of the way on, even when the field no longer works its scene out (the last ticks
   before a warp or a battle) and there is nothing else to show */
static int n60_fades(void) { return n60.fading_tick != 0 && n60.fading_tick + 1 == n60.tick; }

/* a fade that plays a layout sets it up in its first draw; the extra draw, which goes without
   the scene's hook, would show the scene with nothing over it there */
static int n60_layout_fade_starts(Context *ctx) {
    for (int i = 0; i < n60.fade_count; i++) {
        uint32_t fade = n60.fades[i].at;
        if (n60_fade_runs(ctx, fade) && mem_read32(ctx, fade + FADE_DRAWS) == 0
            && !n60_fade_is(ctx, fade, FADE_KIND, FADE_KINDS_OF_COLOUR, sizeof FADE_KINDS_OF_COLOUR)) return 1;
    }
    return 0;
}

RECOMP_OVERRIDE(0x0014CB18) {
    N60_ONCE(FADE_DRAW);
    uint32_t fade = ctx->r[0];
    Fade *seen = n60_fade(fade);
    float colour[FADE_CHANNELS];
    n60_fade_colour(ctx, fade, colour);
    if (n60_keeps((FADE_END - FADE_DRAWS_WANTED) / 4)) {
        /* the extra draw's count is not to stay; and it shows a colour between the one the
           game's draw of the tick before showed and the one this tick's will */
        for (uint32_t at = FADE_DRAWS_WANTED; at < FADE_END; at += 4) n60_keep(ctx, fade + at);
        if (seen && seen->tick + 1 == n60.tick && n60_fade_is(ctx, fade, FADE_KIND, FADE_KINDS_OF_COLOUR, sizeof FADE_KINDS_OF_COLOUR)) {
            float part = n60_halfway_part();
            /* the picture of the tick before is the one the screen was captured from in its own
               draw, which this draw shows under its colour: there that picture has nothing over it */
            int over_its_capture = !seen->captured && mem_read8(ctx, fade + FADE_CAPTURED);
            for (int i = 0; i < FADE_CHANNELS; i++) {
                uint32_t channel = 4u * (uint32_t)i;
                /* what the game's own draw of the tick before showed: its colour, or nothing, and
                   a fade that showed nothing starts from its first colour */
                float before = over_its_capture ? (i == FADE_ALPHA ? 0.0f : colour[i])
                    : seen->shown ? seen->colour[i] : n60_read_float(ctx, fade + FADE_FROM + channel);
                uint32_t between = n60_bits(before + part * (colour[i] - before));
                /* from and to the same colour, the game's sum gives it at any count */
                mem_write32(ctx, fade + FADE_FROM + channel, between);
                mem_write32(ctx, fade + FADE_TO + channel, between);
                mem_write32(ctx, fade + FADE_COLOUR + channel, between);
            }
        }
    } else if (seen) {
        /* the game's own draw: a fade going on is a reason for the next tick's extra picture */
        seen->ran = (uint8_t)n60_fade_runs(ctx, fade);
        seen->shown = (uint8_t)(mem_read8(ctx, fade + FADE_STATE) != FADE_STATE_NOT_DRAWN && mem_read8(ctx, fade + FADE_HIDDEN) == 0);
        seen->captured = mem_read8(ctx, fade + FADE_CAPTURED);
        if (seen->ran || memcmp(seen->colour, colour, sizeof colour) != 0) n60.fading_tick = n60.tick;
        seen->tick = n60.tick;
        memcpy(seen->colour, colour, sizeof colour);
    }
    N60_RUN(FADE_DRAW);
}

/* the call that sets a layout's panes and materials from its frames */
static Call n60_layout_set_panes(Context *ctx, uint32_t layout) {
    uint32_t panes = mem_read32(ctx, layout + LAYOUT_PANES);
    return (Call){
        .function = panes ? mem_read32(ctx, mem_read32(ctx, panes) + PANES_SET_FROM_FRAMES) : 0u,
        .r = { panes, mem_read8(ctx, layout + LAYOUT_PANES_OPTION) },
    };
}

/* the update is about to step a layout's frame by step: noted, once for a frame in a tick */
static void n60_layout_frame_seen(Context *ctx, uint32_t layout, uint32_t frame_at, float step) {
    for (int i = 0; i < n60.layout_frame_count; i++) {
        if (n60.layout_frames[i].frame_at != frame_at) continue;
        n60.layout_frames[i].step += step;
        return;
    }
    if (n60.layout_frame_count < MAX_LAYOUT_FRAMES)
        n60.layout_frames[n60.layout_frame_count++] = (LayoutFrame){
            .frame_at = frame_at, .before = n60_read_float(ctx, frame_at), .step = step, .layout = layout,
            .set_panes = n60_layout_set_panes(ctx, layout),
        };
}

/* the update animates a layout: noted, once in a tick, with what it keeps at LAYOUT_PANES */
static void n60_layout_seen(Context *ctx, uint32_t layout) {
    for (int i = 0; i < n60.layout_count; i++)
        if (n60.layouts[i] == layout) return;
    if (n60.layout_count == MAX_LAYOUTS) return;
    n60.layouts[n60.layout_count] = layout;
    n60.layout_panes[n60.layout_count++] = mem_read32(ctx, layout + LAYOUT_PANES);
}

static int n60_link_among(uint32_t link, const uint32_t *among, size_t count) {
    for (size_t i = 0; i < count; i++)
        if (link == among[i]) return 1;
    return 0;
}

RECOMP_OVERRIDE(0x0014E1A0) {
    N60_ONCE(LAYOUT_ANIMATE);
    int in_draw = n60.half_draw && n60_link_among(ctx->r[14], LAYOUT_ANIMATE_IN_DRAW_RETURNS, sizeof LAYOUT_ANIMATE_IN_DRAW_RETURNS / sizeof LAYOUT_ANIMATE_IN_DRAW_RETURNS[0]);
    int in_update = n60.recording && n60_link_among(ctx->r[14], LAYOUT_ANIMATE_IN_UPDATE_RETURNS, sizeof LAYOUT_ANIMATE_IN_UPDATE_RETURNS / sizeof LAYOUT_ANIMATE_IN_UPDATE_RETURNS[0]);
    if (in_update) n60_layout_seen(ctx, ctx->r[0]);
    if (in_draw || in_update) {
        /* in a draw each frame is set back so that the step leaves it as far on as the picture
           is: the extra draw's by the part of the tick it shows, the game's own by the rest */
        float part = n60_halfway_part(), back = n60.extra_draw ? 1.0f - part : part;
        uint32_t layout = ctx->r[0], count = mem_read32(ctx, layout + LAYOUT_SLOT_COUNT);
        for (uint32_t i = 0; i < count; i++) {
            uint32_t slot = mem_read32(ctx, layout + LAYOUT_SLOTS) + LAYOUT_SLOT_BYTES * i;
            uint32_t animation = mem_read32(ctx, slot + LAYOUT_SLOT_ANIMATION);
            int steps = animation != 0;
            for (int f = 0; f < 4; f++) steps = steps && mem_read8(ctx, slot + LAYOUT_SLOT_FLAGS[f]);
            if (!steps) continue;
            uint32_t frame_at = animation + LAYOUT_ANIMATION_FRAME;
            float speed = n60_read_float(ctx, slot + LAYOUT_SLOT_SPEED);
            if (in_draw) n60_write_float(ctx, frame_at, n60_read_float(ctx, frame_at) - back * speed);
            else if (speed != 0.0f) n60_layout_frame_seen(ctx, layout, frame_at, speed);
        }
    }
    N60_RUN(LAYOUT_ANIMATE);
}

RECOMP_OVERRIDE(0x0037C96C) {
    N60_ONCE(VIEW_POSITION);
    n60_aim_seen(ctx, N60_VIEW_POSITION);
    N60_RUN(VIEW_POSITION);
}

RECOMP_OVERRIDE(0x0037C9C0) {
    N60_ONCE(VIEW_TARGET);
    n60_aim_seen(ctx, N60_VIEW_TARGET);
    N60_RUN(VIEW_TARGET);
}

RECOMP_OVERRIDE(0x004621E4) {
    N60_ONCE(CAMERA_AIM);
    n60_aim_seen(ctx, N60_CAMERA_AIM);
    N60_RUN(CAMERA_AIM);
}

RECOMP_OVERRIDE(0x0045F614) {
    N60_ONCE(CAMERA_PUSH);
    if (n60.recording) {
        /* it goes with the camera aimed this tick at the same point */
        for (int i = 0; i < n60.aim_count; i++) {
            Aim *seen = &n60.aims[i];
            if (seen->tick != n60.tick || seen->call.function != N60_CAMERA_AIM || seen->call.r[1] != ctx->r[1]) continue;
            seen->push = n60_call_here(ctx, N60_CAMERA_PUSH);
            seen->push.aims = seen->push.has_block = 1;
            for (int w = 0; w < BLOCK_WORDS; w++) seen->push.block[w] = mem_read32(ctx, ctx->r[2] + 4u * (uint32_t)w);
            seen->pushes = 1;
        }
    }
    N60_RUN(CAMERA_PUSH);
}

RECOMP_OVERRIDE(0x003977D8) {
    N60_ONCE(ANIMATION_STEP);
    if (n60.recording && n60.animation_count < MAX_ANIMATIONS) {
        uint32_t animation = ctx->r[0];
        n60.animations[n60.animation_count++] = (Animation){
            .animation = animation,
            .before = n60_read_float(ctx, animation + ANIMATION_FRAME),
            .step = n60_read_float(ctx, animation + ANIMATION_STEP),
        };
    }
    N60_RUN(ANIMATION_STEP);
}

/* ---- the places of panes ------------------------------------------------------------------ */

/* after the update: notes where a pane is, and where it was a tick ago when the tick before
   noted it too */
static void n60_pane_seen(Context *ctx, uint32_t pane) {
    uint32_t at = pane + PANE_TRANSLATION;
    /* a table three quarters full starts over: its panes are a tick without a halfway place */
    if (4 * n60.pane_count >= 3 * MAX_PANES) {
        memset(n60.panes, 0, sizeof n60.panes);
        n60.pane_count = 0;
    }
    uint32_t slot = (at / 4u) & (MAX_PANES - 1);
    while (n60.panes[slot].at && n60.panes[slot].at != at) slot = (slot + 1) & (MAX_PANES - 1);
    Place *seen = &n60.panes[slot];
    if (!seen->at) {
        seen->at = at;
        n60.pane_count++;
    }
    if (seen->tick == n60.tick) return;
    Vec3 now = n60_read_vec(ctx, at);
    /* a new entry has tick 0, which no tick is: the first tick counts from 1 */
    seen->before = seen->tick != 0 && seen->tick + 1 == n60.tick ? seen->now : now;
    seen->now = now;
    seen->moved = (uint8_t)((n60_flags() & N60_PANES) && n60_moved(seen->before, seen->now));
    seen->tick = n60.tick;
    n60.panes_moved += seen->moved;
}

/* after the update: every pane of the layouts it animated that still have what they had then,
   by their trees. a child is only taken when it names the pane it was found under as its
   parent, so nothing but a pane is read as one */
static void n60_panes_seen(Context *ctx) {
    static uint32_t pending[MAX_PANES_A_TICK];
    int left = MAX_PANES_A_TICK;
    for (int i = 0; i < n60.layout_count; i++) {
        uint32_t panes = n60.layout_panes[i];
        if (!panes || mem_read32(ctx, n60.layouts[i] + LAYOUT_PANES) != panes) continue;
        int count = 0;
        uint32_t root = mem_read32(ctx, panes + PANES_ROOT);
        if (root) pending[count++] = root;
        while (count > 0 && left > 0) {
            uint32_t pane = pending[--count], children = pane + PANE_CHILDREN;
            left--;
            n60_pane_seen(ctx, pane);
            for (uint32_t node = mem_read32(ctx, children); node && node != children && count < MAX_PANES_A_TICK; node = mem_read32(ctx, node)) {
                if (mem_read32(ctx, node - PANE_LINK + PANE_PARENT) != pane) break;
                pending[count++] = node - PANE_LINK;
            }
        }
    }
}

/* before the extra draw: the panes that moved, part of the way from where they were a tick
   ago, where nothing has set them since (the layouts' animations set theirs again for the
   halfway picture); put back after that draw, with their flags */
static void n60_place_panes(Context *ctx, float part) {
    for (int i = 0; i < MAX_PANES; i++) {
        const Place *seen = &n60.panes[i];
        if (!seen->at || seen->tick != n60.tick || !seen->moved) continue;
        Vec3 is = n60_read_vec(ctx, seen->at);
        if (memcmp(&is, &seen->now, sizeof is) != 0) continue;
        if (!n60_keeps(4)) return;
        for (uint32_t w = 0; w < 3; w++) n60_keep(ctx, seen->at + 4u * w);
        n60_keep(ctx, seen->at - PANE_TRANSLATION + PANE_FLAGS);
        n60_write_vec(ctx, seen->at, n60_between_vec(seen->before, seen->now, part));
    }
}

/* ---- the steps ---------------------------------------------------------------------------- */

/* an animation the game stepped a whole step forward with the short evaluator, which can be
   evaluated anywhere in that step */
static int n60_animation_steps_plainly(Context *ctx, const Animation *seen) {
    float now = n60_read_float(ctx, seen->animation + ANIMATION_FRAME);
    return seen->step > ANIMATION_WHOLE_STEP && now == seen->before + seen->step
        && n60_read_float(ctx, seen->animation + ANIMATION_END) < ANIMATION_SHORT_END;
}

static Call n60_evaluate(Context *ctx, const Animation *seen, float frame) {
    Call call = { .function = N60_ANIMATION_EVALUATE };
    call.r[0] = seen->animation + ANIMATION_STATE;
    call.r[1] = mem_read32(ctx, seen->animation + ANIMATION_VALUES);
    call.vfp[0] = n60_bits(frame);
    return call;
}

/* where a view's own place puts it */
static Vec3 n60_view_eye(Context *ctx, uint32_t view) {
    Vec3 eye;
    for (int i = 0; i < 3; i++) eye.v[i] = n60_read_float(ctx, view + VIEW_PLACE + 4u * (uint32_t)MATRIX_TRANSLATION[i]);
    return eye;
}

/* after the update: where the views it worked out from their place are, and were a tick ago
   when the tick before noted them too */
static void n60_views_seen(Context *ctx) {
    for (int c = 0; c < n60.scene_call_count; c++) {
        if (n60.scene_calls[c].function != N60_VIEW_FROM_PLACE) continue;
        uint32_t view = n60.scene_calls[c].r[0];
        int at = 0;
        while (at < n60.view_count && n60.views[at].at != view) at++;
        /* a full table starts over: its views are a tick without a place a tick ago */
        if (at == MAX_VIEWS) at = n60.view_count = 0;
        if (at == n60.view_count) n60.views[n60.view_count++] = (Place){ .at = view };
        Place *seen = &n60.views[at];
        Vec3 eye = n60_view_eye(ctx, view);
        seen->before = seen->tick != 0 && seen->tick + 1 == n60.tick ? seen->now : eye;
        seen->now = eye;
        seen->tick = n60.tick;
    }
}

/* after the scene is worked out halfway: whether every such view is where its two ticks have
   it, or near: not at a cut, nor on the bend of the curve next to one */
static int n60_views_between(Context *ctx) {
    for (int i = 0; i < n60.view_count; i++) {
        const Place *seen = &n60.views[i];
        if (seen->tick != n60.tick) continue;
        Vec3 halfway = n60_view_eye(ctx, seen->at);
        for (int a = 0; a < 3; a++) {
            float low = seen->before.v[a] < seen->now.v[a] ? seen->before.v[a] : seen->now.v[a];
            float high = seen->before.v[a] < seen->now.v[a] ? seen->now.v[a] : seen->before.v[a];
            float reach = 0.5f * (high - low) + VIEW_REACH;
            if (high - low >= JUMP_DISTANCE || !(halfway.v[a] >= low - reach && halfway.v[a] <= high + reach)) return 0;
        }
    }
    return 1;
}

/* after the update: whether the object of every call it noted still has the class it had then.
   an update that ends a scene may aim and work out its camera and then destroy it (ORAS: declining
   a nickname after a catch), and a destructor changes the class word; calls made again on such an
   object write into freed memory and the game stops for good */
static int n60_call_object_kept(Context *ctx, const Call *call) {
    return mem_read32(ctx, n60_call_object(call)) == call->object_class;
}

static int n60_noted_objects_kept(Context *ctx) {
    for (int i = 0; i < n60.scene_call_count; i++)
        if (!n60_call_object_kept(ctx, &n60.scene_calls[i])) return 0;
    for (int i = 0; i < n60.aim_count; i++) {
        const Aim *seen = &n60.aims[i];
        if (seen->tick != n60.tick) continue;
        if (!n60_call_object_kept(ctx, &seen->call) || (seen->pushes && !n60_call_object_kept(ctx, &seen->push))) return 0;
    }
    for (int i = 0; i < n60.node_frame_count; i++) {
        const NodeFrame *seen = &n60.node_frames[i];
        if (seen->tick == n60.tick && !n60_call_object_kept(ctx, &seen->call)) return 0;
    }
    return 1;
}

/* after the update: where everything it placed is now, and how many things the halfway
   picture would show away from where tick N has them. nothing is changed. */
static int n60_measure(Context *ctx) {
    uint32_t flags = n60_flags();
    int away = 0;
    for (int i = 0; i < n60.place_count; i++) {
        Place *seen = &n60.places[i];
        if (seen->tick != n60.tick) continue;
        seen->now = n60_read_vec(ctx, seen->at);
        seen->moved = (uint8_t)((flags & N60_MODELS) && n60_moved(seen->before, seen->now));
        away += seen->moved;
    }
    for (int i = 0; i < n60.layout_frame_count; i++) {
        LayoutFrame *seen = &n60.layout_frames[i];
        Call set_panes = n60_layout_set_panes(ctx, seen->layout);
        seen->plain = (flags & N60_LAYOUTS) && n60_read_float(ctx, seen->frame_at) == seen->before + seen->step
            && seen->set_panes.function != 0 && set_panes.function == seen->set_panes.function && set_panes.r[0] == seen->set_panes.r[0];
        away += seen->plain;
    }
    n60_panes_seen(ctx);
    away += n60.panes_moved;
    n60_views_seen(ctx);
    for (int i = 0; i < n60.aim_count; i++) {
        Aim *seen = &n60.aims[i];
        if (seen->tick != n60.tick || !(flags & N60_CAMERAS)) seen->moved = 0;
        away += seen->moved;
    }
    for (int i = 0; i < n60.node_frame_count; i++) {
        NodeFrame *seen = &n60.node_frames[i];
        float went = seen->now - seen->before;
        seen->moved = (uint8_t)((flags & N60_NODE_FRAMES) && seen->tick == n60.tick && seen->calls == 1 && went > 0.0f && went <= NODE_FRAMES_MOST);
        away += seen->moved;
    }
    if (flags & N60_MODELS)
        for (int i = 0; i < MAX_MATRICES; i++) away += n60.matrices[i].tick == n60.tick && n60.matrices[i].moved;
    for (int i = 0; i < n60.stepper_count; i++) {
        Stepper *seen = &n60.steppers[i];
        seen->plain = n60_read_float(ctx, seen->frame_at) == seen->before + seen->step && n60_read_float(ctx, seen->step_at) == seen->step;
        away += seen->plain && (flags & N60_STEPPERS);
    }
    if (flags & N60_ANIMATION)
        for (int i = 0; i < n60.animation_count; i++) away += n60_animation_steps_plainly(ctx, &n60.animations[i]);
    away += n60_fades();
    away += n60.moved_set_count;
    return away;
}

/* the view that goes with what a camera's setter is given, or none */
static uint32_t n60_view_of(Context *ctx, uint32_t object) {
    if (mem_read32(ctx, object) == VIEW_CLASS) return object;
    return mem_read32(ctx, object + AIMED_VIEW) == VIEW_CLASS ? object + AIMED_VIEW : 0u;
}

/* puts everything at its halfway place (back 0) or its own (back 1), and lists the calls that
   work everything out from there */
static void n60_place(Context *ctx, int back) {
    uint32_t flags = n60_flags();
    float part = back ? 1.0f : n60_halfway_part();
    n60.call_count = 0;
    if (flags & N60_ANIMATION) {
        for (int i = 0; i < n60.animation_count; i++) {
            const Animation *seen = &n60.animations[i];
            if (!n60_animation_steps_plainly(ctx, seen) && !back) continue;
            if (back && n60_read_float(ctx, seen->animation + ANIMATION_PREVIOUS) != seen->before + seen->step) continue;
            n60.calls[n60.call_count++] = n60_evaluate(ctx, seen, seen->before + (back ? 1.0f : 0.5f) * seen->step);
        }
    }
    n60.part = part;
    /* the scene steps these again when it is worked out, the plain ones from where they were. a
       frame evaluated after its step shows part of the step by being stepped part of it; one
       evaluated before its step, by being evaluated that much short of where the update's was;
       one that may be read either side of its step, by starting that much short and being
       stepped the whole step, which is right on both sides */
    n60.stepper_next = 0;
    for (int i = 0; i < n60.stepper_count; i++) n60.steppers[i].met = 0;
    if (!(flags & N60_TEST_NO_SCENE_CALLS)) {
        float shown = (flags & N60_STEPPERS) ? part : 1.0f;
        for (int i = 0; i < n60.stepper_count; i++) {
            const Stepper *seen = &n60.steppers[i];
            if (seen->evaluated_at) n60_write_float(ctx, seen->evaluated_at, seen->plain ? seen->evaluated - (1.0f - shown) * seen->step : seen->evaluated);
            if (!seen->plain) continue;
            n60_write_float(ctx, seen->frame_at, seen->read_around ? seen->before - (1.0f - shown) * seen->step : seen->before);
            n60_write_float(ctx, seen->step_at, seen->evaluated_at || seen->read_around ? seen->step : shown * seen->step);
        }
    }
    /* a layout's frames, and for each layout with any the call that sets its panes from them */
    uint32_t layouts[MAX_LAYOUTS];
    int layout_count = 0;
    for (int i = 0; i < n60.layout_frame_count; i++) {
        const LayoutFrame *seen = &n60.layout_frames[i];
        if (!seen->plain) continue;
        n60_write_float(ctx, seen->frame_at, seen->before + part * seen->step);
        int at = 0;
        while (at < layout_count && layouts[at] != seen->layout) at++;
        if (at < layout_count || layout_count == MAX_LAYOUTS) continue;
        layouts[layout_count++] = seen->layout;
        n60.calls[n60.call_count++] = seen->set_panes;
    }
    for (int i = 0; i < n60.aim_count; i++) {
        Aim *seen = &n60.aims[i];
        if (seen->tick != n60.tick || (flags & N60_TEST_NO_CAMERA_CALLS)) continue;
        seen->call.aim = seen->push.aim = n60_between_vec(seen->before, seen->now, seen->moved ? part : 1.0f);
        n60.calls[n60.call_count++] = seen->call;
        if (seen->pushes) n60.calls[n60.call_count++] = seen->push;
    }
    if (flags & N60_TEST_NO_SCENE_CALLS) return;
    /* node animations put at a frame, before the scene's pass applies them: at the frame half a
       tick back, a real half step of the animation by the game's own code. back at the tick they
       are put at the frame of the tick before and then at their own, so that the frame they keep
       as the one before is the update's again */
    for (int i = 0; i < n60.node_frame_count; i++) {
        const NodeFrame *seen = &n60.node_frames[i];
        if (!seen->moved) continue;
        Call call = seen->call;
        if (back) {
            call.vfp[0] = n60_bits(seen->before);
            n60.calls[n60.call_count++] = call;
        }
        call.vfp[0] = n60_bits(n60_between(seen->before, seen->now, part));
        n60.calls[n60.call_count++] = call;
    }
    for (int i = 0; i < n60.scene_call_count; i++) n60.calls[n60.call_count++] = n60.scene_calls[i];
    /* then the views of the cameras aimed, where the update's calls do not have them, since the
       draw reads them */
    for (int i = 0; i < n60.aim_count; i++) {
        const Aim *seen = &n60.aims[i];
        uint32_t view = n60_view_of(ctx, seen->call.r[0]);
        int noted = seen->tick != n60.tick || seen->call.function != N60_VIEW_POSITION || !view;
        for (int c = 0; c < n60.scene_call_count && !noted; c++)
            noted = (n60.scene_calls[c].function == N60_VIEW_MATRICES || n60.scene_calls[c].function == N60_VIEW_FROM_PLACE) && n60.scene_calls[c].r[0] == view;
        if (!noted) n60.calls[n60.call_count++] = (Call){ .function = N60_VIEW_MATRICES, .r = { view, VIEW_FROM_PLACE } };
    }
}

/* after the scene is worked out again: the matrices the update wrote outright, part of the way
   from what they were a tick ago */
static void n60_place_matrices(Context *ctx, float part) {
    if (!(n60_flags() & N60_MODELS)) part = 1.0f;
    for (int i = 0; i < MAX_MATRICES; i++) {
        const Matrix *seen = &n60.matrices[i];
        if (seen->tick != n60.tick) continue;
        for (int f = 0; f < MATRIX_FLOATS; f++)
            n60_write_float(ctx, seen->at + 4u * (uint32_t)f, n60_between(seen->before[f], seen->now[f], seen->moved ? part : 1.0f));
    }
}

/* after the animations are back at their own frame: the frame before it as the update left it */
static void n60_settle_animations(Context *ctx) {
    if (!(n60_flags() & N60_ANIMATION)) return;
    for (int i = 0; i < n60.animation_count; i++) {
        const Animation *seen = &n60.animations[i];
        if (n60_read_float(ctx, seen->animation + ANIMATION_FRAME) == seen->before + seen->step
            && n60_read_float(ctx, seen->animation + ANIMATION_PREVIOUS) == seen->before + 0.5f * seen->step)
            n60_write_float(ctx, seen->animation + ANIMATION_PREVIOUS, seen->before);
    }
}

/* makes a guest call that comes back into the main loop's override */
static uint32_t n60_run(Context *ctx, const Call *call) {
    memcpy(ctx->r, call->r, sizeof call->r);
    for (int i = 0; i < STACK_ARGUMENTS; i++) mem_write32(ctx, ctx->r[13] + 4u * (uint32_t)i, call->stack[i]);
    memcpy(ctx->vfp, call->vfp, sizeof call->vfp);
    if (call->aims) {
        ctx->r[1] = n60_frame(ctx) + 4u * FRAME_AIM;
        n60_write_vec(ctx, ctx->r[1], call->aim);
    }
    if (call->has_block) {
        ctx->r[2] = n60_frame(ctx) + 4u * FRAME_BLOCK;
        for (int w = 0; w < BLOCK_WORDS; w++) mem_write32(ctx, ctx->r[2] + 4u * (uint32_t)w, call->block[w]);
    }
    ctx->r[14] = N60_MAIN_LOOP;
    ctx->r[15] = call->function;
    ctx->thumb = 0;
    TAIL_CALL(recomp_call);
}

static uint32_t n60_leave(Context *ctx);

/* everything at tick N again, worked out by the calls of n60_place */
static uint32_t n60_go_back(Context *ctx) {
    if (n60_flags() & N60_TEST_STAY) return n60_leave(ctx);
    n60_place(ctx, 1);
    n60_frame_set(ctx, FRAME_STEP, STEP_BACK);
    n60_frame_set(ctx, FRAME_NEXT_CALL, 1);
    if (n60.call_count == 0) {
        n60_place_matrices(ctx, 1.0f);
        n60_settle_animations(ctx);
        return n60_leave(ctx);
    }
    return n60_run(ctx, &n60.calls[0]);
}

/* the main loop itself, coming back into the override */
static uint32_t n60_run_main_loop(Context *ctx) {
    ctx->r[0] = n60_frame_get(ctx, FRAME_LOOP);
    ctx->r[14] = N60_MAIN_LOOP;
    TAIL_CALL(N60_MAIN_LOOP_ORIGINAL);
}

static uint64_t n60_clock(const Context *ctx) { return ctx->tick_end - (uint64_t)(int64_t)ctx->budget; }

/* whether the extra picture's work, going by what it took the last time, still fits the refresh */
static int n60_has_room(void) {
    return (float)(n60.update_done - n60.pass_began + n60.extra_cost) <= REFRESH_ROOM * (float)REFRESH_TICKS;
}

/* a pass's record holds its tick mixed with a number of this run's own, so that the record in a
   state saved by another run is not taken for one whose notes are here */
static uint32_t n60_record_tick(void) {
    static uint32_t run;
    if (run == 0) run = ((uint32_t)time(NULL) * 0x9E3779B1u ^ (uint32_t)(uintptr_t)&run) | 0x80000000u;
    return n60.tick ^ run;
}

static uint32_t n60_leave(Context *ctx) {
    if (n60.tick != 0 && n60.drawn_tick == n60.tick) n60.extra_cost = n60_clock(ctx) - n60.update_done;
    uint32_t link = n60_frame_get(ctx, FRAME_LINK);
    ctx->r[0] = n60_frame_get(ctx, FRAME_RESULT);
    n60_frame_set(ctx, FRAME_MAGIC, 0);
    n60_frame_set(ctx, FRAME_TICK, 0); /* nothing of this run's own stays on the game's stack */
    ctx->r[13] += FRAME_BYTES;
    n60.recording = 0;
    n60.part = 0.0f;
    n60_log_tick();
    RETURN_TO(link);
}

/* with two draws to a tick each goes on by half a step, and by a whole one again in a scene
   that draws every refresh by itself */
static void n60_set_draw_step(Context *ctx, uint32_t loop) {
    int halves = mem_read8(ctx, loop + LOOP_FRAME_MODE) == FRAME_MODE_EVERY_OTHER && (n60_flags() & N60_ENABLED) && (n60_flags() & N60_DRAW_STEP);
    float step = n60_read_float(ctx, loop + LOOP_DRAW_STEP);
    if (step == (halves ? DRAW_STEP_WHOLE : DRAW_STEP_HALF)) n60_write_float(ctx, loop + LOOP_DRAW_STEP, halves ? DRAW_STEP_HALF : DRAW_STEP_WHOLE);
}

RECOMP_OVERRIDE(0x0010E4F4) {
    int resumed = mem_read32(ctx, n60_frame(ctx)) == FRAME_MAGIC_VALUE && n60_frame_get(ctx, FRAME_STEP) <= STEP_DONE
        && n60_frame_get(ctx, FRAME_STEP) >= STEP_HALFWAY;
    if (!resumed) {
        uint32_t loop = ctx->r[0];
        int updates = mem_read8(ctx, loop + LOOP_FRAME_MODE) == FRAME_MODE_EVERY_OTHER && mem_read8(ctx, loop + LOOP_ODD_REFRESH) == 0;
        /* no pass is under way here; one that was, before a state was loaded, leaves nothing behind */
        n60.recording = n60.extra_draw = 0;
        n60.part = 0.0f;
        n60.kept_count = 0;
        n60_set_draw_step(ctx, loop);
        /* the game's own draw of a tick whose halfway picture was drawn is the second of two */
        n60.half_draw = !updates && n60.drawn_tick == n60.tick && n60.tick != 0
            && mem_read8(ctx, loop + LOOP_FRAME_MODE) == FRAME_MODE_EVERY_OTHER;
        if (!updates || !(n60_flags() & N60_ENABLED)) TAIL_CALL(N60_MAIN_LOOP_ORIGINAL);
        /* the update's refresh: note what it works out, and come back here after it */
        uint32_t link = ctx->r[14];
        ctx->r[13] -= FRAME_BYTES;
        n60.tick++;
        n60.pass_began = n60_clock(ctx);
        n60.animation_count = n60.scene_call_count = n60.stepper_count = n60.layout_frame_count = n60.particle_count = n60.moved_set_count = n60.particle_values = n60.strays = n60.steppers_missed = n60.away = n60.placed = 0;
        n60.layout_count = n60.panes_moved = 0;
        n60.recording = 1;
        n60_frame_set(ctx, FRAME_MAGIC, FRAME_MAGIC_VALUE);
        n60_frame_set(ctx, FRAME_STEP, STEP_HALFWAY);
        n60_frame_set(ctx, FRAME_NEXT_CALL, 0);
        n60_frame_set(ctx, FRAME_TICK, n60_record_tick());
        n60_frame_set(ctx, FRAME_LINK, link);
        n60_frame_set(ctx, FRAME_LOOP, loop);
        return n60_run_main_loop(ctx);
    }

    uint32_t step = n60_frame_get(ctx, FRAME_STEP), next = n60_frame_get(ctx, FRAME_NEXT_CALL);
    uint32_t loop = n60_frame_get(ctx, FRAME_LOOP), scenes = mem_read32(ctx, loop + LOOP_SCENES);
    /* a state loaded part way: what was noted is gone, so the rest is left out. what the record
       itself holds is still put right; values already put halfway stay as the state has them */
    if (n60_frame_get(ctx, FRAME_TICK) != n60_record_tick()) {
        n60_print("native60: a state loaded part way through a pass, at step %u, call %u", step, next);
        /* coming back from the update itself: what it returned is not in the record yet */
        if (step == STEP_HALFWAY && next == 0) n60_frame_set(ctx, FRAME_RESULT, ctx->r[0]);
        /* coming back from the extra draw: the loop is still on its draw refresh */
        if (step == STEP_DRAW) {
            mem_write8(ctx, loop + LOOP_ODD_REFRESH, 1);
            mem_write32(ctx, scenes + SCENES_UPDATED, n60_frame_get(ctx, FRAME_UPDATED));
        }
        n60.extra_draw = n60.half_draw = 0;
        n60.kept_count = 0;
        n60.drawn_tick = 0;
        return n60_leave(ctx);
    }

    if (step == STEP_HALFWAY && next == 0) {
        /* the update is done */
        n60.recording = 0;
        n60_frame_set(ctx, FRAME_RESULT, ctx->r[0]);
        n60.update_done = n60_clock(ctx);
        int away = n60.away = n60_measure(ctx);
        int draws = scenes && mem_read8(ctx, loop + LOOP_ODD_REFRESH) == 1 && (n60.scene_call_count > 0 || n60_fades()) && !n60.steppers_missed
            && !n60_layout_fade_starts(ctx) && n60_has_room() && n60_noted_objects_kept(ctx);
        if (!draws || (!away && !(n60_flags() & N60_ALWAYS))) return n60_leave(ctx);
        n60_place(ctx, 0);
    }
    if (step == STEP_HALFWAY || step == STEP_BACK) {
        if (next < (uint32_t)n60.call_count) {
            n60_frame_set(ctx, FRAME_NEXT_CALL, next + 1);
            return n60_run(ctx, &n60.calls[next]);
        }
        n60_frame_set(ctx, FRAME_NEXT_CALL, 0);
        n60_frame_set(ctx, FRAME_STEP, step + 1);
        n60_place_matrices(ctx, step == STEP_BACK ? 1.0f : n60_halfway_part());
        if (step == STEP_BACK) {
            n60_settle_animations(ctx);
            return n60_leave(ctx);
        }
        /* a camera that would be shown off its way: no halfway picture this tick */
        if (!n60_views_between(ctx)) return n60_go_back(ctx);
        /* draw the halfway picture: the loop takes its draw refresh, without the scene's hook for it */
        n60_frame_set(ctx, FRAME_UPDATED, mem_read32(ctx, scenes + SCENES_UPDATED));
        mem_write32(ctx, scenes + SCENES_UPDATED, 0);
        n60.drawn_tick = n60.tick;
        n60.half_draw = n60.extra_draw = 1;
        n60_place_particles(ctx, n60_halfway_part());
        n60_place_panes(ctx, n60_halfway_part());
        return n60_run_main_loop(ctx);
    }
    n60_put_back(ctx);
    n60.half_draw = 0;
    /* STEP_DRAW: the picture is drawn; the loop is put back on its update's refresh, and everything at tick N */
    mem_write8(ctx, loop + LOOP_ODD_REFRESH, 1);
    mem_write32(ctx, scenes + SCENES_UPDATED, n60_frame_get(ctx, FRAME_UPDATED));
    return n60_go_back(ctx);
}

