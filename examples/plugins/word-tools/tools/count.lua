-- words_count: words, lines and characters of a workspace file, and its
-- most frequent words (how many: the plugin's `top` setting).
return {
  name = "words_count",
  description = "Count the words, lines and characters of a text file in the workspace and list its most frequent words.",
  parameters = {
    type = "object",
    properties = {
      path = { type = "string", description = "The file, relative to the workspace." },
    },
    required = { "path" },
  },
  capabilities = { "fs.read" },
  run = function(args)
    local text = oscar.fs.read(args.path)
    local lines = 0
    for _ in text:gmatch("\n") do
      lines = lines + 1
    end
    if #text > 0 and text:sub(-1) ~= "\n" then
      lines = lines + 1
    end
    local words, seen = 0, {}
    for word in text:gmatch("%S+") do
      words = words + 1
      local key = word:lower():gsub("[^%w']", "")
      if #key > 0 then
        seen[key] = (seen[key] or 0) + 1
      end
    end
    local ranked = {}
    for word, n in pairs(seen) do
      ranked[#ranked + 1] = { word = word, count = n }
    end
    table.sort(ranked, function(a, b)
      if a.count == b.count then
        return a.word < b.word
      end
      return a.count > b.count
    end)
    local top = tonumber((oscar.config or {}).top) or 5
    local most = {}
    for i = 1, math.min(top, #ranked) do
      most[i] = ranked[i].word .. " " .. ranked[i].count
    end
    return {
      path = args.path,
      words = words,
      lines = lines,
      characters = utf8.len(text) or #text,
      most_frequent = most,
    }
  end,
}
