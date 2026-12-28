# ============================================================================
# Solilang MVC Routes Configuration
# ============================================================================

# Note: Middleware in app/middleware/ is loaded automatically.
# - global_only middleware runs for ALL requests
# - scope_only middleware must be explicitly scoped using: middleware("name", -> { ... })

# Root path
get("/", "home#index")
get("/ai", "home#ai")
get("/ai/pilot", "home#pilot")
get("/playground", "playground#index")

# Public routes
get("/health", "home#health")
get("/up", "home#up")

# ============================================================================
# Documentation
# ============================================================================

get("/docs", "docs#index")

# Getting Started
get("/docs/getting-started/introduction", "docs#getting_started_introduction")
get("/docs/getting-started/installation", "docs#getting_started_installation")
get("/docs/getting-started/configuration", "docs#getting_started_configuration")
get("/docs/getting-started/upgrading", "docs#getting_started_upgrading")
get("/docs/getting-started/comparison", "docs#getting_started_comparison")
get("/docs/getting-started/benchmarks", "docs#getting_started_benchmarks")
get("/roadmap", "docs#redirect_roadmap")
get("/docs/getting-started/roadmap", "docs#getting_started_roadmap")
get("/docs/getting-started/changelog", "docs#getting_started_changelog")

# Core Concepts
get("/docs/core-concepts/routing", "docs#core_concepts_routing")
get("/docs/core-concepts/controllers", "docs#core_concepts_controllers")
get("/docs/core-concepts/middleware", "docs#core_concepts_middleware")
get("/docs/core-concepts/views", "docs#core_concepts_views")
get("/docs/core-concepts/forms", "docs#core_concepts_forms")
get("/docs/core-concepts/websockets", "docs#core_concepts_websockets")
get("/docs/core-concepts/streaming", "docs#core_concepts_streaming")
get("/docs/core-concepts/liveview", "docs#core_concepts_liveview")
get("/docs/core-concepts/eui", "docs#core_concepts_eui")
get("/docs/eui/overview", "docs#eui_overview")
get("/docs/eui/styling", "docs#eui_styling")
get("/docs/eui/events", "docs#eui_events")
get("/docs/eui/assets", "docs#eui_assets")
get("/docs/eui/widgets-layout", "docs#eui_widgets_layout")
get("/docs/eui/widgets-input", "docs#eui_widgets_input")
get("/docs/eui/widgets-data", "docs#eui_widgets_data")
get("/docs/eui/widgets-internals", "docs#eui_widgets_internals")
get("/docs/core-concepts/client-interactivity", "docs#core_concepts_client_interactivity")
get("/docs/core-concepts/i18n", "docs#core_concepts_i18n")
get("/docs/core-concepts/request-params", "docs#core_concepts_request_params")
get("/docs/core-concepts/error-pages", "docs#core_concepts_error_pages")
get("/docs/core-concepts/engines", "docs#core_concepts_engines")
get("/docs/core-concepts/feature-flags", "docs#core_concepts_feature_flags")
get("/docs/core-concepts/vertical-slices", "docs#core_concepts_vertical_slices")
get("/docs/core-concepts/ports-and-adapters", "docs#core_concepts_ports_and_adapters")

# Database
get("/docs/database/configuration", "docs#database_configuration")
get("/docs/database/multi-database", "docs#database_multi_database")
get("/docs/database/multi-tenant", "docs#database_multi_tenant")
get("/docs/database/postgres", "docs#database_postgres")
get("/docs/database/mysql", "docs#database_mysql")
get("/docs/database/sqlite", "docs#database_sqlite")
get("/docs/database/models", "docs#database_models")
get("/docs/database/query-builder", "docs#database_query_builder")
get("/docs/database/relationships", "docs#database_relationships")
get("/docs/database/validations", "docs#database_validations")
get("/docs/database/domain-events", "docs#database_domain_events")
get("/docs/database/state-machines", "docs#database_state_machines")
get("/docs/database/finders", "docs#database_finders")
get("/docs/database/analytics", "docs#database_analytics")
get("/docs/database/search", "docs#database_search")
get("/docs/database/advanced", "docs#database_advanced")
get("/docs/database/migrations", "docs#database_migrations")

# Security
get("/docs/security/authentication", "docs#security_authentication")
get("/docs/security/authorization", "docs#security_authorization")
get("/docs/security/oidc-provider", "docs#security_oidc_provider")
get("/docs/security/saml", "docs#security_saml")
get("/docs/security/scim", "docs#security_scim")
get("/docs/security/privacy", "docs#security_privacy")
get("/docs/security/oauth-client", "docs#security_oauth_client")
get("/docs/security/sessions", "docs#security_sessions")
get("/docs/security/defaults", "docs#security_defaults")
get("/docs/security/spam", "docs#security_spam")

# Internals (Markdown views — www/docs/internals/*.md)
get("/docs/internals", "docs#internals_index")
get("/docs/internals/pipeline", "docs#internals_pipeline")
get("/docs/internals/interpreter", "docs#internals_interpreter")
get("/docs/internals/vm", "docs#internals_vm")
get("/docs/internals/serve", "docs#internals_serve")
get("/docs/internals/database", "docs#internals_database")
get("/docs/internals/rust-api", "docs#internals_rust_api")
get("/docs/internals/native", "docs#internals_native")

# Development Tools
get("/docs/development-tools/live-reload", "docs#development_tools_live_reload")
get("/docs/development-tools/static-server", "docs#development_tools_static_server")
get("/docs/development-tools/openapi", "docs#development_tools_openapi")
get("/docs/development-tools/debugging", "docs#development_tools_debugging")
get("/docs/development-tools/observability", "docs#development_tools_observability")
get("/docs/development-tools/scaffold", "docs#development_tools_scaffold")
get("/docs/development-tools/deploy", "docs#development_tools_deploy")
get("/docs/development-tools/ci-cd", "docs#development_tools_ci_cd")
get("/docs/development-tools/desktop", "docs#development_tools_desktop")
get("/docs/development-tools/edge", "docs#development_tools_edge")
get("/docs/development-tools/native-bridge", "docs#development_tools_native_bridge")
get("/docs/development-tools/auto-update", "docs#development_tools_auto_update")
get("/docs/native/notifications", "docs#native_notifications")
get("/docs/native/camera", "docs#native_camera")
get("/docs/native/scanning", "docs#native_scanning")
get("/docs/native/geolocation", "docs#native_geolocation")
get("/docs/native/motion-sensors", "docs#native_motion_sensors")
get("/docs/native/device", "docs#native_device")
get("/docs/native/deep-links", "docs#native_deep_links")
get("/docs/native/push-apple", "docs#native_push_apple")
get("/docs/native/push-android", "docs#native_push_android")
get("/docs/native/devices", "docs#native_devices")
get("/docs/native/clients", "docs#native_clients")
get("/docs/native/offline", "docs#native_offline")
get("/docs/native/platform-limits", "docs#native_platform_limits")
get("/docs/development-tools/editor-integration", "docs#development_tools_editor_integration")
get("/docs/development-tools/formatting", "docs#development_tools_formatting")
get("/docs/development-tools/ai-agents", "docs#development_tools_ai_agents")
get("/docs/development-tools/ai-evals", "docs#development_tools_ai_evals")
get("/docs/development-tools/linting", "docs#development_tools_linting")
get("/docs/development-tools/error-codes", "docs#development_tools_error_codes")
get("/docs/development-tools/graph", "docs#development_tools_graph")

# Language Reference
get("/docs/language", "docs#language_index")
get("/docs/language/variables-types", "docs#language_variables_types")
get("/docs/language/operators", "docs#language_operators")
get("/docs/language/control-flow", "docs#language_control_flow")
get("/docs/language/error-handling", "docs#language_error_handling")
get("/docs/language/functions", "docs#language_functions")
get("/docs/language/strings", "docs#language_strings")
get("/docs/language/arrays", "docs#language_arrays")
get("/docs/language/hashes", "docs#language_hashes")
get("/docs/language/collections", "docs#language_collections")
get("/docs/language/classes-oop", "docs#language_classes_oop")
get("/docs/language/pattern-matching", "docs#language_pattern_matching")
get("/docs/language/enums", "docs#language_enums")
get("/docs/language/value-objects", "docs#language_value_objects")
get("/docs/language/pipeline-operator", "docs#language_pipeline_operator")
get("/docs/language/integers", "docs#language_integers")
get("/docs/language/floats", "docs#language_floats")
get("/docs/language/booleans", "docs#language_booleans")
get("/docs/language/null", "docs#language_null")
get("/docs/language/decimal", "docs#language_decimal")
get("/docs/language/symbols", "docs#language_symbols")
get("/docs/language/modules", "docs#language_modules")
get("/docs/language/blocks", "docs#language_blocks")
get("/docs/language/metaprogramming", "docs#language_metaprogramming")
get("/docs/language/native-kernels", "docs#language_native_kernels")
get("/docs/language/zeus", "docs#language_zeus")

# Builtins Reference
get("/docs/builtins", "docs#builtins_index")
get("/docs/builtins/core", "docs#builtins_core")
get("/docs/builtins/system", "docs#builtins_system")
get("/docs/builtins/http", "docs#builtins_http")
get("/docs/builtins/s3", "docs#builtins_s3")
get("/docs/builtins/json", "docs#builtins_json")
get("/docs/builtins/ai", "docs#builtins_ai")
get("/docs/builtins/crypto", "docs#builtins_crypto")
get("/docs/builtins/xml-signatures", "docs#builtins_xml_signatures")
get("/docs/builtins/jwt", "docs#builtins_jwt")
get("/docs/builtins/paseto", "docs#builtins_paseto")
get("/docs/builtins/webauthn", "docs#builtins_webauthn")
get("/docs/builtins/vapid", "docs#builtins_vapid")
get("/docs/builtins/pdf", "docs#builtins_pdf")
get("/docs/builtins/pdf-templates", "docs#pdf_templates")
get("/docs/builtins/pdf-editor", "docs#pdf_editor")
get("/docs/builtins/pdf-studio", "docs#pdf_studio")
post("/docs/builtins/pdf-studio/layout", "docs#pdf_studio_layout")
get("/docs/builtins/pdf-playground", "docs#pdf_playground")
post("/docs/builtins/pdf-playground/render", "docs#pdf_playground_render")
get("/docs/builtins/regex", "docs#builtins_regex")
get("/docs/builtins/env", "docs#builtins_env")
get("/docs/builtins/datetime", "docs#builtins_datetime")
get("/docs/builtins/duration", "docs#builtins_duration")
get("/docs/builtins/validation", "docs#builtins_validation")
get("/docs/builtins/session", "docs#builtins_session")
get("/docs/builtins/jobs", "docs#builtins_jobs")
get("/docs/builtins/testing", "docs#builtins_testing")
get("/docs/builtins/i18n", "docs#builtins_i18n")
get("/docs/builtins/cache", "docs#builtins_cache")
get("/docs/builtins/kv", "docs#builtins_kv")
get("/docs/builtins/es", "docs#builtins_es")
get("/docs/builtins/solidb", "docs#builtins_solidb")
get("/docs/builtins/rate-limit", "docs#builtins_rate_limit")
get("/docs/builtins/url", "docs#builtins_url")
get("/docs/builtins/logger", "docs#builtins_logger")
get("/docs/builtins/metrics", "docs#builtins_metrics")
get("/docs/builtins/resilience", "docs#builtins_resilience")
get("/docs/builtins/toml-yaml", "docs#builtins_toml_yaml")
get("/docs/builtins/semaphore", "docs#builtins_semaphore")
get("/docs/builtins/money", "docs#builtins_money")
get("/docs/builtins/security-headers", "docs#builtins_security_headers")
get("/docs/builtins/hardening", "docs#builtins_hardening")
get("/docs/builtins/upload", "docs#builtins_upload")
get("/docs/builtins/soap", "docs#builtins_soap")
get("/docs/builtins/xml", "docs#builtins_xml")
get("/docs/builtins/pop3", "docs#builtins_pop3")
get("/docs/builtins/imap", "docs#builtins_imap")
get("/docs/builtins/mailer", "docs#builtins_mailer")
get("/docs/builtins/markdown", "docs#builtins_markdown")
get("/docs/builtins/image", "docs#builtins_image")
get("/docs/builtins/file", "docs#builtins_file")
get("/docs/builtins/bytes", "docs#builtins_bytes")
get("/docs/builtins/spreadsheet", "docs#builtins_spreadsheet")
get("/docs/builtins/websocket", "docs#builtins_websocket")

# Utility
get("/docs/utility/base64", "docs#utility_base64")
get("/docs/utility/encoding", "docs#utility_encoding")

# Testing
get("/docs/testing", "docs#testing")
get("/docs/testing-browser", "docs#testing_browser")
get("/docs/testing-acceptance", "docs#testing_acceptance")
get("/docs/testing-quick-reference", "docs#testing_quick_reference")

# ============================================================================
# Blog
# ============================================================================

get("/docs/blog", "blog#index")
# The posts as entries for the search modal (layouts/_search_modal), built from
# blog_manifest so a new post is searchable without editing search-index.json.
get("/docs/blog/search-index", "blog#search_index")
get("/docs/blog/:slug", "blog#show")

# ============================================================================
# Backward Compatibility Redirects (old flat URLs -> new hierarchical URLs)
# ============================================================================

get("/docs/introduction", "docs#redirect_introduction")
get("/docs/installation", "docs#redirect_installation")
get("/docs/configuration", "docs#redirect_configuration")
get("/docs/routing", "docs#redirect_routing")
get("/docs/controllers", "docs#redirect_controllers")
get("/docs/middleware", "docs#redirect_middleware")
get("/docs/views", "docs#redirect_views")
get("/docs/websockets", "docs#redirect_websockets")
get("/docs/liveview", "docs#redirect_liveview")
get("/docs/i18n", "docs#redirect_i18n")
get("/docs/request-params", "docs#redirect_request_params")
get("/docs/error-pages", "docs#redirect_error_pages")
get("/docs/database", "docs#redirect_database")
get("/docs/models", "docs#redirect_models")
get("/docs/migrations", "docs#redirect_migrations")
get("/docs/authentication", "docs#redirect_authentication")
get("/docs/sessions", "docs#redirect_sessions")
get("/docs/validation", "docs#redirect_validation")
get("/docs/live-reload", "docs#redirect_live_reload")
get("/docs/debugging", "docs#redirect_debugging")
get("/docs/scaffold", "docs#redirect_scaffold")
get("/docs/soli-language", "docs#redirect_soli_language")

# ============================================================================
# WebSocket Demo
# ============================================================================

get("/websocket", "websocket#demo")
router_websocket("/ws/chat", "websocket#chat_handler")

# ============================================================================
# Client Interactivity Demo (HTMx + Alpine.js showcase)
# ============================================================================

get("/demos", "demos#index")
get("/demos/client-interactivity", "demos#index")

# Fragment endpoints called by HTMx widgets on the demo page.
# These are intentionally stateless (no DB writes, no session mutation), so
# we exempt them from same-origin CSRF gating — useful when the docs site
# is reached through a reverse proxy that masks Origin/Referer.
skip_csrf("/demos/api/*")
post("/demos/api/like", "demos#like")
get("/demos/api/search", "demos#search")
get("/demos/api/tab/:id", "demos#tab_body")
patch("/demos/api/todo", "demos#todo_update")
post("/demos/api/notify", "demos#notify")
get("/demos/api/counter", "demos#counter")
delete("/demos/api/item", "demos#delete_item")
get("/demos/api/modal-form", "demos#modal_form")
get("/demos/api/user-form", "demos#user_form")
get("/demos/api/chart", "demos#chart")
get("/demos/api/users", "demos#users")
patch("/demos/api/user/:id", "demos#user_update")
delete("/demos/api/user/:id", "demos#user_delete")
post("/demos/api/users", "demos#user_create")

# ============================================================================
# LiveView Routes
# ============================================================================

# Register LiveView components with their controller handlers
router_live("counter", "live#counter")
router_live("metrics", "live#metrics")
router_live("desk", "live#desk")
router_live("desk_pulse", "live#desk_pulse")

# ============================================================================
# EUI Routes
# ============================================================================

# Pocket Garden, playable inside its blog post (docs/blog/pocket-garden-eui.md):
# the browser client opens /_eui/session/pocket-garden on this host.
router_eui("pocket-garden", "pocket_garden#pocket_garden", "pocket_garden#pocket_garden_view")

# ============================================================================
# Wildcard Route Examples
# ============================================================================
# These demonstrate the dynamic action resolution feature:
# Path /wildcard/* maps to wildcard_controller.sl functions
# Example: /wildcard/demo → wildcard#demo

get("/wildcard/*", "wildcard#*")

# ============================================================================
# Splat Route Examples
# ============================================================================
# Splat routes use *param_name to capture remaining path segments
# The captured value includes a leading slash

get("/files/*filepath", "home#files_demo")
get("/api/*version/users/*id", "home#api_demo")
get("/*catchall", "home#catchall_demo")
