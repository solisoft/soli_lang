def nested_exit
  for outer in [1, 2]
    try
      for inner in [3, 4]
        return inner
      end
    finally
      break
    end
  end
  99
end

print(nested_exit())
