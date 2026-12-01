use laravel::routing::Router;

use crate::controllers::bench;

pub fn routes(route: &mut Router) {
    route.get("/json", bench::json_only);
    route.get("/template", bench::template_only);
    route.get("/db", bench::db_json);
    route.get("/db-template", bench::db_template);
    route.get("/db-hydrated", bench::db_hydrated);
    route.post("/w", bench::w_create);
    route.patch("/w", bench::w_update);
    route.delete("/w", bench::w_delete);
}
