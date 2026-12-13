# Home controller - handles routes at /

class HomeController extends Controller
    # GET /up
    def up
        render_text("UP")
    end

    # GET /
    def index
        render("home/index", {
            "title": "Welcome",
            "message": "The Modern MVC Framework for Soli",
            "meta": {
                "title": "Soli — The Rails doctrine, in one Rust binary.",
                "description": "Convention over configuration, enterprise auth (SAML, OIDC, SCIM), background jobs, LiveView, PDF/Factur-X and tests in a single Rust binary. No Redis, no Sidekiq, no node_modules.",
                "path": "/"
            }
        }, {"layout": "layouts/home"})
    end

    # GET /ai
    def ai
        evals = {
            "generated_at": null,
            "harness": "soli-evals/0.2",
            "runs_per_model": 3,
            "models": [],
            "tasks": [],
            "note": "No paid run committed yet."
        }
        path = "data/ai_evals.json"
        path = "www/data/ai_evals.json" unless File.exists(path)
        if File.exists(path)
            evals = json_parse(File.read(path)) rescue evals
        end
        render("home/ai", {
            "title": "Soli is built for AI",
            "evals": evals,
            "meta": {
                "title": "Soli is built for AI — agents, RAG and a code graph",
                "description": "One way to do each thing, a short language and a full stack: code agents write in few tokens and humans can review, with the LLM and retrieval layer included.",
                "path": "/ai"
            }
        }, {"layout": "layouts/landing"})
    end

    # GET /ai/pilot
    def pilot
        folder = "public/data"
        folder = "www/public/data" unless File.exists(folder + "/agent-duel.json")
        duel = JSON.parse(File.read(folder + "/agent-duel.json"))
        pilot_rows = JSON.parse(File.read(folder + "/agent-solutions.json"))
        samples = []
        for entry in [
            [duel, "claude/claude-opus-5-5/plain", "Claude Code · Opus 5.5"],
            [duel, "codex/gpt-6.3-astra/plain", "Codex · GPT-6.3 Astra"],
            [pilot_rows, "agy/gemini-4-neon-medium/plain", "Gemini 4 Neon Medium"],
            [pilot_rows, "grok/grok-4.7/plain", "Grok Build · 4.7"]
        ]
            for row in entry[0]
                if row["task"] == "commit-uncertain" && row["config"] == entry[1]
                    samples.push({"agent": entry[2], "code": row["code"]})
                end
            end
        end
        render("home/pilot", {
            "samples": samples,
            "title": "The Soli agent pilot",
            "meta": {
                "title": "Opus, Astra, Gemini Neon and Grok — Compare generated Soli code",
                "description": "Explore four Soli exercises with Claude Code, Codex, Gemini Neon and Grok.",
                "path": "/ai/pilot"
            }
        }, {"layout": "layouts/landing"})
    end

    # GET /health
    def health
        render_json({
            "status": "ok"
        })
    end

    # GET /docs - redirect to documentation
    def docs_redirect
        {
            "status": 302,
            "headers": {"Location": "/docs.html"},
            "body": ""
        }
    end

    # GET /files/*filepath - Splat route demo
    def files_demo
        render_json({
            "route": "files_demo",
            "params": req["params"]
        })
    end

    # GET /api/*version/users/*id - Multi-splat route demo
    def api_demo
        render_json({
            "route": "api_demo",
            "params": req["params"]
        })
    end

    # GET /*catchall — any path no other route claims: a 404 page, not JSON
    def catchall_demo
        render("home/not_found", {
            "title": "Page not found",
            "layout": "layouts/docs",
            "requested_path": req["path"] || ""
        }, {"status": 404})
    end
end
