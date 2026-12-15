--!nocheck
-- The runner supplies the header's frame count and a writer for complete lines.
return function(defaultFrames, measureTime, write, firstTimedFrame, setPhase)
	local RunService = game:GetService("RunService")

	local PH = {}
	local traced = {}
	local actions = {}
	local labels = {}
	local lines = table.create(4096)
	local frame = 0
	local connections = {}
	local failure = nil
	local finished = false
	local timing

	local function emit(s)
		lines[#lines + 1] = s
	end

	local function escape(value, pattern)
		return (string.gsub(tostring(value), pattern, function(char) return string.format("%%%02X", string.byte(char)) end))
	end

	local function name(inst, given)
		if given then
			assert(not labels[given], "duplicate trace label: " .. given)
			labels[given] = 1
			return escape(given, "[%%%s]")
		end
		local n = inst.Name
		local k = (labels[n] or 0) + 1
		labels[n] = k
		return escape(if k == 1 then n else n .. "#" .. k, "[%%%s]")
	end

	-- Unit quaternion of a CFrame's rotation, w >= 0 (Shepperd), so both engines print the same numbers for the same matrix
	local function quat(cf)
		local _, _, _, m00, m01, m02, m10, m11, m12, m20, m21, m22 = cf:GetComponents()
		local tr = m00 + m11 + m22
		local qw, qx, qy, qz
		if tr > 0 then
			local s = math.sqrt(tr + 1) * 2
			qw, qx, qy, qz = 0.25 * s, (m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s
		elseif m00 > m11 and m00 > m22 then
			local s = math.sqrt(1 + m00 - m11 - m22) * 2
			qw, qx, qy, qz = (m21 - m12) / s, 0.25 * s, (m01 + m10) / s, (m02 + m20) / s
		elseif m11 > m22 then
			local s = math.sqrt(1 + m11 - m00 - m22) * 2
			qw, qx, qy, qz = (m02 - m20) / s, (m01 + m10) / s, 0.25 * s, (m12 + m21) / s
		else
			local s = math.sqrt(1 + m22 - m00 - m11) * 2
			qw, qx, qy, qz = (m10 - m01) / s, (m02 + m20) / s, (m12 + m21) / s, 0.25 * s
		end
		if qw < 0 then
			qw, qx, qy, qz = -qw, -qx, -qy, -qz
		end
		return qx, qy, qz, qw
	end

	local function describe(...)
		local out = table.create(select("#", ...))
		for i = 1, select("#", ...) do
			local v = select(i, ...)
			local t = typeof(v)
			if t == "Instance" then
				out[i] = v.Name
			elseif t == "EnumItem" then
				out[i] = v.Name
			elseif t == "number" then
				out[i] = string.format("%.9g", v)
			else
				out[i] = tostring(v)
			end
		end
		return table.concat(out, " ")
	end

	-- Make a part from a property table; Parent is set last (workspace unless given)
	function PH.part(props, parent)
		local class = props.ClassName or "Part"
		local p = Instance.new(class)
		for k, v in props do
			if k ~= "ClassName" and k ~= "Parent" then
				p[k] = v
			end
		end
		p.Parent = parent or props.Parent or workspace
		return p
	end

	function PH.trace(part, label)
		traced[#traced + 1] = { part, name(part, label), "p" }
		return part
	end

	function PH.traceModel(model, label)
		local p = model.PrimaryPart or model:FindFirstChild("HumanoidRootPart")
		traced[#traced + 1] = { p, name(model, label), "p" }
		return model
	end

	function PH.traceHumanoid(h, label)
		traced[#traced + 1] = { h, name(h.Parent or h, label), "h" }
		return h
	end

	function PH.watch(signal, label, fmt)
		label = escape(label, "[%%%s]")
		local connection = signal:Connect(function(...)
			if finished then return end
			local ok, value = pcall(fmt or describe, ...)
			if ok then
				emit("e" .. frame .. " " .. label .. " " .. escape(value, "[%%\r\n]"))
			else
				failure = tostring(value)
			end
		end)
		table.insert(connections, connection)
		return connection
	end

	function PH.at(n, fn)
		local list = actions[n]
		if not list then
			list = {}
			actions[n] = list
		end
		list[#list + 1] = fn
	end

	function PH.note(label, value)
		emit("n" .. frame .. " " .. escape(label, "[%%%s]") .. " " .. escape(describe(value), "[%%\r\n]"))
	end

	function PH.frame()
		return frame
	end

	PH.rng = Random.new(1)

	local function sample()
		for _, t in traced do
			local inst = t[1]
			if t[3] == "p" then
				if inst and inst:IsDescendantOf(game) then
					local cf = inst.CFrame
					local qx, qy, qz, qw = quat(cf)
					local v = inst.AssemblyLinearVelocity
					local w = inst.AssemblyAngularVelocity
					emit(string.format(
						"f%d %s %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g %.9g",
						frame, t[2], cf.X, cf.Y, cf.Z, qx, qy, qz, qw, v.X, v.Y, v.Z, w.X, w.Y, w.Z
					))
				else
					emit("f" .. frame .. " " .. t[2] .. " gone")
				end
			else
				local h = inst
				if not h:IsDescendantOf(game) then
					emit("h" .. frame .. " " .. t[2] .. " gone")
					continue
				end
				local md = h.MoveDirection
				emit(string.format(
					"h%d %s %s %s %.9g %.9g %.9g %s",
					frame, t[2], h:GetState().Name, h.FloorMaterial.Name, md.X, md.Y, md.Z, tostring(h.Jump)
				))
			end
		end
	end

	local function runActions(n)
		local list = actions[n]
		if list then
			actions[n] = nil
			for _, fn in list do
				fn()
			end
		end
	end

	-- Runs the scenario for `frames` frames (PostSimulation firings), sampling after each; then prints every line.
	function PH.close()
		for _, connection in connections do
			connection:Disconnect()
		end
		table.clear(connections)
	end

	function PH.run(frames)
		frames = frames or defaultFrames
		assert(not finished and frames == defaultFrames, "PH.run must run the frame count in the header once")
		runActions(0)
		sample()
		local start, elapsed, simulated, timed = nil, 0, 0, 0
		local stats = if measureTime then game:GetService("Stats") else nil
		table.insert(connections, RunService.PreSimulation:Connect(function()
			frame += 1
			if actions[frame] then
				local ok, problem = pcall(runActions, frame)
				if not ok then failure = tostring(problem) end
			end
			if frame >= firstTimedFrame and setPhase then setPhase(true, frame) end
			if measureTime and frame >= firstTimedFrame then start = os.clock() end
		end))
		while frame < frames do
			local dt = RunService.PostSimulation:Wait()
			if failure then error(failure, 0) end
			if frame == 0 then continue end
			if measureTime and start then
				local interval = os.clock() - start
				elapsed += interval
				simulated += dt
				timed += 1
				local ok, step, contacts, moving, fps = pcall(function()
					return stats.PhysicsStepTime, stats.ContactsCount, stats.MovingPrimitivesCount, workspace:GetRealPhysicsFPS()
				end)
				local counters = if ok then string.format("%.9g %d %d %.9g", step, contacts, moving, fps) else "unavailable"
				emit(string.format("PH-PERF %d %.9g %.9g %s", frame, interval, dt, counters))
				start = nil
			end
			if frame >= firstTimedFrame and setPhase then setPhase(false, frame) end
			sample()
		end
		finished = true
		PH.close()
		if measureTime then
			timing = string.format("PH-TIME %.17g %.17g %d", elapsed, simulated, timed)
		end
	end

	function PH.flush()
		assert(finished, "scenario returned without PH.run")
		-- Batch complete records after sampling, keeping trace formatting out of the measured interval.
		local first, bytes = 1, 0
		for i, line in lines do
			if bytes + #line > 8192 and i > first then
				write(table.concat(lines, "\n", first, i - 1))
				first, bytes = i, 0
			end
			bytes += #line + 1
		end
		if first <= #lines then write(table.concat(lines, "\n", first)) end
		write("PH-END " .. #lines)
		if timing then write(timing) end
		table.clear(lines)
	end

	return PH
end
