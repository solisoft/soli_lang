# The benchmark adds one scope at a time outside the measured requests.
class ScalingController < Controller
  def seed
    scope_id = params["id"].to_i
    rows = []
    for requirement in 1..88
      rows.push({"series": "scale", "scope_id": scope_id, "requirement": requirement})
    end
    render_json(Sample.create_many(rows))
  end

  def broad
    rows = Sample.where({"series": "scale"}).all
    selected = rows.filter { |row| row.scope_id == 1 }
    render_json(selected.map(&:requirement))
  end

  def scoped
    rows = Sample.where({"series": "scale", "scope_id": 1}).limit(88).all
    render_json(rows.map(&:requirement))
  end
end
