-- A dump of instance trees that runs alike in Lune and in r-engine: every instance below `spec.tops` (children of `game`), its class,
-- the properties `spec.all` names and those `spec.at[<its path>]` names (each it has), every attribute and its tags (sorted, as
-- GetTags gives them in a client). One line each, sorted by path.
local function num(n: number): string
	if n ~= n then
		return "nan"
	end
	if n == math.huge then
		return "inf"
	end
	if n == -math.huge then
		return "-inf"
	end
	if n == 0 and 1 / n < 0 then
		return "-0"
	end
	if n == math.floor(n) and math.abs(n) < 2 ^ 63 then
		return string.format("%.0f", n)
	end
	return string.format("%.17g", n)
end

local enc
local function list(t)
	local out = {}
	for i, x in t do
		out[i] = enc(x)
	end
	return table.concat(out, ",")
end

enc = function(v): string
	local t = typeof(v)
	if t == "nil" then
		return "nil"
	elseif t == "boolean" then
		return tostring(v)
	elseif t == "number" then
		return num(v)
	elseif t == "string" then
		-- (%q writes a newline as a backslash and the newline itself: one line here)
		return (string.gsub(string.format("%q", v), "\n", "n"))
	elseif t == "Vector3" or t == "Vector3int16" then
		return t .. "(" .. num(v.X) .. "," .. num(v.Y) .. "," .. num(v.Z) .. ")"
	elseif t == "Vector2" or t == "Vector2int16" then
		return t .. "(" .. num(v.X) .. "," .. num(v.Y) .. ")"
	elseif t == "Color3" then
		return "Color3(" .. num(v.R) .. "," .. num(v.G) .. "," .. num(v.B) .. ")"
	elseif t == "UDim" then
		return "UDim(" .. num(v.Scale) .. "," .. num(v.Offset) .. ")"
	elseif t == "UDim2" then
		return "UDim2(" .. num(v.X.Scale) .. "," .. num(v.X.Offset) .. "," .. num(v.Y.Scale) .. "," .. num(v.Y.Offset) .. ")"
	elseif t == "CFrame" then
		return "CFrame(" .. list({ v:GetComponents() }) .. ")"
	elseif t == "EnumItem" then
		return tostring(v)
	elseif t == "BrickColor" then
		return "BrickColor(" .. num(v.Number) .. ")"
	elseif t == "NumberRange" then
		return "NumberRange(" .. num(v.Min) .. "," .. num(v.Max) .. ")"
	elseif t == "NumberSequence" then
		local k = {}
		for i, p in v.Keypoints do
			k[i] = num(p.Time) .. ":" .. num(p.Value) .. ":" .. num(p.Envelope)
		end
		return "NumberSequence(" .. table.concat(k, ",") .. ")"
	elseif t == "ColorSequence" then
		local k = {}
		for i, p in v.Keypoints do
			k[i] = num(p.Time) .. ":" .. enc(p.Value)
		end
		return "ColorSequence(" .. table.concat(k, ",") .. ")"
	elseif t == "Rect" then
		return "Rect(" .. enc(v.Min) .. "," .. enc(v.Max) .. ")"
	elseif t == "Font" then
		return "Font(" .. enc(v.Family) .. "," .. tostring(v.Weight) .. "," .. tostring(v.Style) .. ")"
	elseif t == "PhysicalProperties" then
		return "PhysicalProperties(" .. list({ v.Density, v.Friction, v.Elasticity, v.FrictionWeight, v.ElasticityWeight }) .. ")"
	elseif t == "Faces" then
		return "Faces(" .. list({ v.Top, v.Bottom, v.Left, v.Right, v.Front, v.Back }) .. ")"
	elseif t == "Axes" then
		return "Axes(" .. list({ v.X, v.Y, v.Z }) .. ")"
	elseif t == "Ray" then
		return "Ray(" .. enc(v.Origin) .. "," .. enc(v.Direction) .. ")"
	elseif t == "Content" then
		local ok, uri = pcall(function()
			return v.Uri
		end)
		return "Content(" .. (if ok then enc(uri) else "?") .. ")"
	elseif t == "Instance" then
		return "Instance(" .. v:GetFullName() .. ")"
	end
	return t .. "<" .. tostring(v) .. ">"
end

local function dump(game: Instance, spec): { string }
	local lines = {}
	local function visit(instance: Instance, path: string)
		table.insert(lines, path .. " " .. instance.ClassName)
		local watch = table.clone(spec.all or {})
		for _, property in (spec.at or {})[path] or {} do
			if not table.find(watch, property) then
				table.insert(watch, property)
			end
		end
		table.sort(watch)
		for _, property in watch do
			local ok, value = pcall(function()
				return (instance :: any)[property]
			end)
			if ok then
				table.insert(lines, path .. " ." .. property .. " = " .. enc(value))
			end
		end
		local attributes = instance:GetAttributes()
		local names = {}
		for name in attributes do
			table.insert(names, name)
		end
		table.sort(names)
		for _, name in names do
			local value = attributes[name]
			table.insert(lines, path .. " @" .. name .. " = " .. typeof(value) .. ":" .. enc(value))
		end
		local tags = instance:GetTags()
		table.sort(tags)
		if #tags > 0 then
			table.insert(lines, path .. " #tags = " .. table.concat(tags, ","))
		end
		local seen = {}
		for _, child in instance:GetChildren() do
			local count = (seen[child.Name] or 0) + 1
			seen[child.Name] = count
			visit(child, path .. "/" .. child.Name .. (if count > 1 then "#" .. count else ""))
		end
	end
	for _, top in spec.tops do
		local instance = game:FindFirstChild(top)
		if instance then
			visit(instance, top)
		else
			table.insert(lines, top .. " (missing)")
		end
	end
	-- (stable: an instance's lines keep their order, instances sort by path)
	local keyed = {}
	for i, line in lines do
		local path = string.match(line, "^(%S+)")
		keyed[i] = { path, i, line }
	end
	table.sort(keyed, function(a, b)
		if a[1] ~= b[1] then
			return a[1] < b[1]
		end
		return a[2] < b[2]
	end)
	local out = {}
	for i, entry in keyed do
		out[i] = entry[3]
	end
	return out
end

return dump
