-- physics: frames=650 context=server tags=perf,pile,sleep perf perf-from=451 studio-version=0.747
-- Set 1000 boxes in two resting layers and measure the largest awake count across the timing window.
game:GetService("Players").CharacterAutoLoads = false

PH.part({
	Name = "Floor",
	Size = Vector3.new(100, 2, 100),
	CFrame = CFrame.new(0, -1, 0),
	Anchored = true,
	CustomPhysicalProperties = PhysicalProperties.new(1, 0.65, 0, 1, 1),
})

local boxes = table.create(1000)
for i = 1, 1000 do
	local index = i - 1
	local col = index % 20
	local row = math.floor(index / 20) % 25
	local layer = math.floor(index / 500)

	local box = PH.part({
		Name = "Box" .. i, Size = Vector3.new(2, 2, 2),
		CFrame = CFrame.new((col - 9.5) * 2.05, 1 + layer * 2, (row - 12) * 2.05),
		CustomPhysicalProperties = PhysicalProperties.new(1, 0.65, 0, 1, 1),
	})
	boxes[i] = box
end
for _, i in { 1, 333, 666, 1000 } do PH.trace(boxes[i]) end

local function summarize()
	local totalY, sumSpeedSquared, highest = 0, 0, -math.huge
	for _, box in boxes do
		local y = box.Position.Y
		local velocity = box.AssemblyLinearVelocity
		totalY += y
		sumSpeedSquared += velocity:Dot(velocity)
		highest = math.max(highest, y)
	end
	PH.note("mean-y", totalY / #boxes)
	PH.note("highest", highest)
	PH.note("rms-speed", math.sqrt(sumSpeedSquared / #boxes))
	PH.note("awake", workspace:GetNumAwakeParts())
end
for _, frame in { 1, 150, 300, 450, 649 } do PH.at(frame, summarize) end

local windowMaxAwake = nil
for frame = 451, 650 do
	PH.at(frame, function()
		local awake = workspace:GetNumAwakeParts()
		if type(awake) == "number" then windowMaxAwake = math.max(windowMaxAwake or 0, awake) end
		if frame == 650 then PH.note("window-max-awake", windowMaxAwake or "unavailable") end
	end)
end

PH.run(650)
