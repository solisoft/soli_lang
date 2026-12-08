# Browser WebAssembly Playground controller (`GET /playground`).
#
# Serves the static client-side Playground UI only — zero user code ever runs on
# the server. Execution happens inside an isolated Web Worker running Soli's
# bytecode VM compiled to `wasm32-unknown-unknown`.

class PlaygroundController extends Controller
  # GET /playground
  def index
    render("playground/index", {
      "title": "Soli Playground — Run Soli in Your Browser (WebAssembly)",
      "on_playground": true,
      "meta": {
        "title": "Soli Playground — Run Soli in Your Browser (WebAssembly)",
        "description": "Try the Soli language, bytecode VM, gradual type checker, linter, formatter, " +
          "and .html.slv templates in your browser via a sandboxed WebAssembly Worker.",
        "path": "/playground"
      }
    }, { "layout": "layouts/landing" })
  end
end
