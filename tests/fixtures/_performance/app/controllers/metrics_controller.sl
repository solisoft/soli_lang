class MetricsController < Controller
  def index
    rows = ScoreReader.scores()
    render_text(rows.length.to_s)
  end

  def raw
    rows = @sdbql{ FOR d IN samples COLLECT WITH COUNT INTO n RETURN n }
    render_text(rows.length.to_s)
  end

  def empty
    render_text("OK")
  end

  def page
    rows = Sample.limit(20).all
    render_text(rows.length.to_s)
  end

  def client
    db = Solidb(getenv("SOLIDB_HOST"), db_name())
    rows = db.query("FOR s IN samples RETURN s")
    render_text(rows.length.to_s)
  end

  def html
    rows = Sample.all
    return {"status": 200, "headers": {"Content-Type": "text/html; charset=utf-8"}, "body": "<html><body>#{rows.length}</body></html>"}
  end

  def text
    db_query_raw("FOR d IN samples COLLECT WITH COUNT INTO n RETURN n")
    render_text("OK")
  end

  def take
    rows = Sample.all
    render_text(rows.take(1).length.to_s)
  end

  def ordered
    rows = Sample.all
    render_text(rows.sort_by(&:active).length.to_s)
  end

  def seed
    for i in 1..40
      Sample.create({"name": "sample", "active": true})
    end
    render_text("OK")
  end
end
