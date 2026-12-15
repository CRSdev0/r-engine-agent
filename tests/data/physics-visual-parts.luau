return function()
    game:GetService("Players").CharacterAutoLoads = false
    local folder = Instance.new("Folder")
    folder.Name, folder.Parent = "PhysicsVisuals", workspace

    local function visual(name, anchored, index)
        local part = Instance.new("Part")
        part.Name, part.Anchored = name, anchored
        part.CanCollide, part.CanTouch, part.CanQuery = false, false, false
        part.CFrame = CFrame.new(index % 40 * 4, 100, math.floor(index / 40) * 4)
        part.Parent = folder
        return part
    end

    local root = visual("VisualRoot", true, 0)
    local limb = visual("VisualLimb", false, 1)
    local motor = Instance.new("Motor6D")
    motor.Part0, motor.Part1, motor.Parent = root, limb, root
    visual("Probe", true, 2)
    local scenery = table.create(997)
    for i = 1, 997 do scenery[i] = visual("Scenery", true, i + 2) end

    local frame = 0
    game:GetService("RunService").PreSimulation:Connect(function()
        frame += 1
        if frame >= 3 and frame <= 8 then
            motor.C0 = CFrame.Angles(0, frame / 20, 0)
            for i, part in scenery do
                part.CFrame = CFrame.new(i % 40 * 4, 100 + frame / 10, math.floor(i / 40) * 4)
            end
        elseif frame >= 9 and frame <= 14 then
            local material = if frame % 2 == 0 then Enum.Material.Metal else Enum.Material.Wood
            for _, part in scenery do
                part.Size = Vector3.new(2, 1 + frame / 20, 2)
                part.Material, part.Name = material, "Scenery" .. frame
            end
        elseif frame >= 15 and frame <= 18 then
            for i = 1, 32 do visual("Temporary", true, i):Destroy() end
        end
    end)
end
