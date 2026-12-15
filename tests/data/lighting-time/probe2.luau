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
		{ "TimeOfDay", "7.5" },
		{ "TimeOfDay", "07:30:15.7" },
		{ "TimeOfDay", "00:00:00.9" },
		{ "TimeOfDay", "23:59:59.9" },
		{ "TimeOfDay", "-0:00:01.5" },
		{ "TimeOfDay", "1:2:3:4" },
		{ "TimeOfDay", "7:" },
		{ "TimeOfDay", ":30" },
		{ "TimeOfDay", "1e1" },
		{ "TimeOfDay", "+5" },
		{ "TimeOfDay", "07:00:00" },
		{ "TimeOfDay", "7" },
		{ "TimeOfDay", "7:00:00" },
		{ "TimeOfDay", 9.25 },
		{ "TimeOfDay", "1e20" },
		{ "ClockTime", 23.9999 },
		{ "ClockTime", 12 },
		{ "ClockTime", 24.0001 },
		{ "ClockTime", 12 },
		{ "ClockTime", -0.0001 },
		{ "ClockTime", 1 / 7200 },
		{ "ClockTime", 3 / 7200 },
		{ "ClockTime", 5 / 7200 },
		{ "ClockTime", 12 },
		{ "ClockTime", -0.5 },
		{ "Minutes", 0.5 / 60 },
		{ "Minutes", 1.5 / 60 },
		{ "Minutes", 0.01 },
		{ "Minutes", 600.75 },
		{ "Minutes", 0.99 / 60 },
		{ "Minutes", -0.5 / 60 },
		{ "Minutes", 0 / 0 },
		{ "Minutes", 1e12 },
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
