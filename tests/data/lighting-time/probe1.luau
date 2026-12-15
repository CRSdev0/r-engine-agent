-- Lighting.ClockTime and TimeOfDay: start values, then each write's result, what reads back, and the change events it fires
-- (Changed and the property signals, in order, after a task.wait). Run(out, side) calls out(line) for each line.
function Run(out, side)
	local Lighting = game:GetService("Lighting")
	local function g(x)
		return if type(x) == "number" then string.format("%.17g", x) else tostring(x)
	end
	local function state()
		return `clock={g(Lighting.ClockTime)} tod={Lighting.TimeOfDay} min={g(Lighting:GetMinutesAfterMidnight())}`
	end
	local events = {}
	Lighting.Changed:Connect(function(name)
		if name == "ClockTime" or name == "TimeOfDay" then
			table.insert(events, "C:" .. name)
		end
	end)
	Lighting:GetPropertyChangedSignal("ClockTime"):Connect(function()
		table.insert(events, "P:ClockTime")
	end)
	Lighting:GetPropertyChangedSignal("TimeOfDay"):Connect(function()
		table.insert(events, "P:TimeOfDay")
	end)
	out(`{side} start {state()}`)
	local steps = {
		{ "ClockTime", 7.1117 },
		{ "ClockTime", 7.1117 },
		{ "TimeOfDay", "07:06:42" },
		{ "TimeOfDay", "07:06:42" },
		{ "TimeOfDay", "13:42:36" },
		{ "ClockTime", 13.71 },
		{ "ClockTime", 25.5 },
		{ "ClockTime", -1.25 },
		{ "ClockTime", 24 },
		{ "ClockTime", 48 },
		{ "ClockTime", 13.9999999 },
		{ "ClockTime", 0.0001 },
		{ "ClockTime", 12.000138888 },
		{ "ClockTime", 12.000416 },
		{ "ClockTime", 1e9 },
		{ "ClockTime", -1e9 },
		{ "ClockTime", math.huge },
		{ "ClockTime", 0 / 0 },
		{ "ClockTime", "7.5" },
		{ "TimeOfDay", "25:00:00" },
		{ "TimeOfDay", "24:00:00" },
		{ "TimeOfDay", "7" },
		{ "TimeOfDay", "7:30" },
		{ "TimeOfDay", "1:2:3" },
		{ "TimeOfDay", "07:30:15.5" },
		{ "TimeOfDay", "12:60:61" },
		{ "TimeOfDay", "-1:00:00" },
		{ "TimeOfDay", " 13:00:00" },
		{ "TimeOfDay", "13:00:00 " },
		{ "TimeOfDay", "abc" },
		{ "TimeOfDay", "" },
		{ "TimeOfDay", "100:00:00" },
		{ "TimeOfDay", 9 },
		{ "Minutes", 600.5 },
		{ "Minutes", -30 },
		{ "Minutes", 1500 },
	}
	for i, step in steps do
		table.clear(events)
		local name, value = step[1], step[2]
		local ok, err = pcall(function()
			if name == "Minutes" then
				Lighting:SetMinutesAfterMidnight(value)
			else
				(Lighting :: any)[name] = value
			end
		end)
		task.wait()
		out(`{side} {string.format("%02d", i)} {name}={g(value)} {if ok then "ok" else "err " .. tostring(err)} {state()} ev={table.concat(events, ",")}`)
	end
end
