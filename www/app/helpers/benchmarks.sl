# The figures behind /docs/getting-started/benchmarks. They live in one file, read
# by the page, its script and tests/benchmarks_spec.sl.
def benchmark_data -> Hash
  folder = "public/data"
  folder = "www/public/data" unless File.exists(folder + "/benchmarks.json")
  JSON.parse(File.read(folder + "/benchmarks.json"))
end
