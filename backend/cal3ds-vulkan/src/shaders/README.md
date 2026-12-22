GLSL of the renderer, and the SPIR-V that is compiled into the program.

`python tools/compile_backend_shaders.py` compiles every `.vert`, `.frag` and `.comp` here to `<file>.spv`
with glslangValidator. Commit both. Load them with `include_bytes!("shaders/<file>.spv")`.

A shader with variants names them in comments, one line each: `//@variant <name> <DEFINE>[=<value>] ...`.
They become `<file>.<name>.spv`. Shared code goes into `.glsl` files (`#include`, with
`GL_GOOGLE_include_directive`).

Each file belongs to the unit that owns the C++ original; see `backend/port_map.tsv`.
