//! Controller built-in functions for SoliLang.
//!
//! This module provides OOP-style controllers with:
//! - Class-based controller architecture
//! - Before/after action hooks
//! - Request context injection
//! - Shared helper methods
//!
//! # Example Usage
//!
//! ```soli
//! class ApplicationController extends Controller {
//!     static {
//!         this.layout = "application";
//!         this.before_action = fn(req) {
//!             let user_id = req.session["user_id"];
//!             if user_id != null {
//!                 req["current_user"] = User.find(user_id);
//!             }
//!             return req;
//!         };
//!     }
//! }
//!
//! class PostsController extends ApplicationController {
//!     static {
//!         this.layout = "posts";
//!         this.before_action(:show, :edit, :update, :delete) = fn(req) {
//!             let post = Post.find(req.params["id"]);
//!             if post == null {
//!                 return error(404, "Post not found");
//!             }
//!             req["post"] = post;
//!             return req;
//!         };
//!     }
//!
//!     fn index(req: Any) -> Any {
//!         let posts = Post.all();
//!         return render("posts/index", { "posts": posts });
//!     }
//!
//!     fn show(req: Any) -> Any {
//!         return render("posts/show", { "post": req["post"] });
//!     }
//!
//!     # Private helper (not exposed as action)
//!     fn _validate_post(req: Any) -> Bool {
//!         return req.params["title"] != null;
//!     }
//! }
//! ```

pub use soli_lint::api_docs;
#[allow(clippy::module_inception)]
pub mod controller;
pub mod registry;
mod static_config;

pub use controller::register_controller_builtins;
pub use registry::CONTROLLER_REGISTRY;

#[cfg(test)]
mod tests {
    #[test]
    fn old_controller_info_without_docs_still_deserializes() {
        let json = r#"{"name":"PostsController","class_name":"posts","actions":[],"before_actions":[],"after_actions":[],"layout":null,"action_layouts":[]}"#;
        let info: super::controller::ControllerInfo = serde_json::from_str(json).unwrap();
        assert!(info.docs.is_empty());
    }
}
