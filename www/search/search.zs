# A single insertion, deletion, substitution or adjacent transposition.
# Inputs are normalized ASCII tokens, never unprocessed natural-language text.
def one_edit(a: String, b: String) -> Bool
  n = a.bytesize
  m = b.bytesize
  return false if n > m + 1 or m > n + 1
  i = 0
  while i < n and i < m and a.byte(i) == b.byte(i)
    i += 1
  end
  return true if i == n or i == m
  j = i
  if n == m
    if i + 1 < n and a.byte(i) == b.byte(i + 1) and a.byte(i + 1) == b.byte(i)
      i += 1
      j += 1
    end
  end
  i += 1 if n >= m
  j += 1 if m >= n
  while i < n
    return false if a.byte(i) != b.byte(j)
    i += 1
    j += 1
  end
  true
end

# One line per term. offsets point into consecutive (document, frequency)
# pairs. Each query word contributes its best match in a document only.
export def rank(vocabulary: String, offsets: Int32[], postings: Int32[], lengths: Int32[], query: String) -> Float[]
  words = vocabulary.lines
  terms = query.split(" ")
  n = lengths.length
  let scores: Float[] = Array.new(n, 0)
  return scores if n == 0 or query.bytesize == 0
  assert(offsets.length == words.length + 1)
  total = 0
  for size in lengths
    total += size
  end
  mean = total.to_f / n.to_f
  return scores if mean == 0.0
  for q in 0...terms.length
    term = terms[q]
    let best: Float[] = Array.new(n, 0)
    for k in 0...words.length
      word = words[k]
      weight = 1.0
      if word != term
        if q + 1 == terms.length and term.bytesize >= 2 and word.starts_with?(term)
          weight = 0.55
        elsif term.bytesize >= 4 and one_edit(term, word)
          weight = 0.32
        else
          next
        end
      end
      start = offsets[k].to_i
      stop = offsets[k + 1].to_i
      count = (stop - start) / 2
      idf = Math.log((n.to_f + 1.0) / (count.to_f + 0.5))
      p = start
      while p < stop
        doc = postings[p].to_i
        freq = postings[p + 1].to_f
        norm = 0.25 + 0.75 * lengths[doc].to_f / mean
        value = weight * (2.0 + idf * freq * 2.2 / (freq + 1.2 * norm))
        best[doc] = value if value > best[doc]
        p += 2
      end
    end
    for i in 0...n
      scores[i] += best[i]
      scores[i] += 12.0 if best[i] > 0.0
    end
  end
  scores
end
