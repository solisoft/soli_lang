class ScoreReader
  static def scores()
    rows = Sample.all
    return rows.filter { |row| row.active }.take(2)
  end
end
