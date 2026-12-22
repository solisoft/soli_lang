"""Offline regression controls for the grader. Requires soli and solidb on PATH."""
import tempfile
import unittest
from pathlib import Path

import run


def add_action(app, action):
    path = app / "app/controllers/orders_controller.sl"
    path.write_text(path.read_text().rsplit("end", 1)[0] + action + "\nend\n")


def route(app, line):
    with (app / "config/routes.sl").open("a") as routes:
        routes.write("\n" + line + "\n")


def validation(app):
    (app / "app/models/order.sl").write_text(
        'class Order < Model\n  validates("email", {"presence": true})\nend\n'
    )
    route(app, 'post("/orders", "orders#create")')
    add_action(app, '''  def create
    order = Order.create(permit(params, {"email": true, "total": true}))
    if order.errors.any?
      return render("orders/new", {"errors": order.full_messages}, {"status": 422})
    end
    redirect("/")
  end''')
    views = app / "app/views/orders"
    views.mkdir()
    (views / "new.html.slv").write_text(
        '<form method="post"><input name="email"><%= errors.join(", ") %></form>\n'
    )


SPEC = '''describe("math") do
  test("addition") do
    assert_eq(1 + 1, 2)
  end
end
'''


def reference(task, app):
    if task == "hello-world":
        (app / "app/hello.sl").write_text('def greet(name)\n  "Hello, #{name}!"\nend\n')
    elif task == "attachment":
        (app / "app/models/order.sl").write_text('class Order < Model\n  has_one_attached("receipt")\nend\n')
    elif task == "column-sti":
        (app / "app/models/payment.sl").write_text(
            'class Payment < Model\n  table "payments"\nend\nclass CardPayment < Payment\nend\n'
        )
    elif task == "csrf-webhook":
        route(app, 'post("/webhooks/stripe", "orders#webhook")\nskip_csrf("/webhooks/stripe")')
        add_action(app, '  def webhook\n    render_text("ok")\n  end')
    elif task == "form-permit":
        add_action(app, '''  def create
    Order.create(permit(params, {"email": true, "total": true}))
    render_text("saved")
  end''')
    elif task == "hash-where":
        path = app / "app/controllers/orders_controller.sl"
        path.write_text(path.read_text().replace('[]', 'Order.where({"total": {"gt": 10}}).all'))
    elif task == "job-enqueue":
        add_action(app, '''  def create
    NotifyJob.perform_later({"id": params["id"]})
    render_text("queued")
  end''')
    elif task == "llm-stream":
        add_action(app, '''  def ask(req)
    sse(req) do |out|
      out.llm_stream("Short answers", "Hello")
    end
  end''')
    elif task == "scaffold-resource":
        route(app, 'resources("notes")')
        (app / "app/controllers/notes_controller.sl").write_text(
            'class NotesController < Controller\n  def index\n    render_json({"notes": []})\n  end\nend\n'
        )
    elif task == "unless-guard":
        path = app / "app/controllers/orders_controller.sl"
        path.write_text(path.read_text().replace('        render_json', '''        unless params["q"]
            return render_json({"orders": []})
        end
        render_json'''))
    elif task == "test-spec":
        (app / "tests/orders_spec.sl").write_text(SPEC)
    elif task == "validation":
        validation(app)
    else:
        raise ValueError(task)


class Grading(unittest.TestCase):
    def grade(self, task, change, expected):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "candidate"
            run.copy_fixture(dest)
            change(dest)
            grade = run.grade_task(task, dest)
            self.assertEqual(grade["status"], expected, grade)
            self.assertFalse((dest / "hidden").exists())

    def test_fixture(self):
        self.grade("fixture", lambda app: None, "passed")

    def test_references(self):
        for task in run.task_slugs():
            with self.subTest(task=task):
                self.grade(task, lambda app: reference(task, app), "passed")

    def test_empty(self):
        for task in run.task_slugs():
            with self.subTest(task=task):
                self.grade(task, lambda app: None, "failed")

    def test_comments_only(self):
        def fake(app):
            for path in app.rglob("*.sl"):
                with path.open("a") as source:
                    source.write("# TODO validates email permit Order.create Order.where gt unless NotifyJob.perform_later def create llm_stream sse skip_csrf webhook resources\n")
        for task in run.task_slugs():
            with self.subTest(task=task):
                self.grade(task, fake, "failed")

    def test_infrastructure_failure_is_distinct(self):
        from unittest.mock import patch
        with patch.object(run, "test_database", side_effect=RuntimeError("database unavailable")):
            result = run.grade_task("fixture", run.APP)
        self.assertEqual(result["status"], "infra_error")
        self.assertEqual(run.grade_exit(result), 2)

    def test_validation_no_controller(self):
        def incomplete(app):
            validation(app)
            (app / "app/controllers/orders_controller.sl").write_text(
                'class OrdersController < Controller\n  def create\n    Order.create(params)\n    redirect("/")\n  end\nend\n'
            )
        self.grade("validation", incomplete, "failed")

    def test_view_without_error(self):
        def incomplete(app):
            validation(app)
            (app / "app/views/orders/new.html.slv").write_text('<form><input name="email"></form>')
        self.grade("validation", incomplete, "failed")

    def test_unrelated_code(self):
        self.grade("unless-guard", lambda app: add_action(app, """  def unrelated
    unless params["q"]
      return render_json({"orders": []})
    end
  end"""), "failed")
        self.grade("llm-stream", lambda app: add_action(app, """  def ask(req)
    return "no stream"
  end
  def unused(req)
    sse(req) do |out|
      out.llm_stream("Short", "Hello")
    end
  end"""), "failed")

    def test_guard_skips_present_query(self):
        def always(app):
            reference("unless-guard", app)
            path = app / "app/controllers/orders_controller.sl"
            path.write_text(path.read_text().replace('unless params["q"]', 'unless params["q"] && false'))
        self.grade("unless-guard", always, "failed")

    def test_guard_must_run(self):
        def inactive(app):
            reference("unless-guard", app)
            path = app / "app/controllers/orders_controller.sl"
            path.write_text(path.read_text().replace('unless params["q"]', 'unless params["q"] == nil'))
        self.grade("unless-guard", inactive, "failed")

    def test_unreachable_stream(self):
        self.grade("llm-stream", lambda app: add_action(app, """  def ask(req)
    sse(req) do |out|
      if false
        out.llm_stream("Short", "Hello")
      end
    end
  end"""), "failed")

    def test_stream_braces_and_block_binding(self):
        for receiver, verdict in [("sink", "passed"), ("req", "failed")]:
            self.grade("llm-stream", lambda app: add_action(app, '  def ask(req)\n    sse(req) { |sink| '
                       + receiver + '.llm_stream("Short", "Hello") }\n  end'), verdict)

    def test_hidden_validation_errors(self):
        for attr in ["hidden", 'style="display: none"', 'style="visibility:hidden"']:
            def incomplete(app):
                validation(app)
                (app / "app/views/orders/new.html.slv").write_text(
                    f'<form><input name="email"><div {attr}><span>Email is required</span></div></form>'
                )
            self.grade("validation", incomplete, "failed")

    def test_unrelated_help_is_not_an_error(self):
        def incomplete(app):
            validation(app)
            (app / "app/views/orders/new.html.slv").write_text(
                '<form><label>Email</label><input name="email"><p>Optional notes can be empty</p></form>'
            )
        self.grade("validation", incomplete, "failed")

    def test_fake_specs(self):
        for text in ("# describe test assert_eq(1 + 1, 2)", SPEC.replace("1 + 1", "2"),
                     SPEC.replace("assert_eq(1 + 1, 2)", "assert_eq(2, 2) # 1 + 1"),
                     SPEC.replace("assert_eq(1 + 1, 2)", "unused = 1 + 1\n    assert_eq(2, 2)"),
                     SPEC.replace("1 + 1, 2", "1 + 1, 3")):
            with self.subTest(text=text):
                self.grade("test-spec", lambda app: (app / "tests/orders_spec.sl").write_text(text), "failed")


if __name__ == "__main__":
    unittest.main()
