-- The recording behind spatial/events.json (src/record/sound_log_tests.rs): where voices are heard from. A Sound in a part that
-- moves (a row a frame) and keeps still (none), its roll-off changed, taken out of the part (flat: emitter null) and put back; a
-- Sound in an attachment of a turned part; a flat Sound (no place on its rows); the listener a CFrame, a part's CFrame, then the
-- camera. Its tones are tests/data/sounds' two_44k_mono.ogg (2 s, rbxassetid://9100000007) and half_44k_mono.ogg (0.5 s,
-- rbxassetid://9100000006), in the run's download cache.
return function(Context)
	local SoundService = game:GetService("SoundService")
	local function Frames(Count)
		for _ = 1, Count do
			task.wait()
		end
	end
	SoundService:SetListener(Enum.ListenerType.CFrame, CFrame.new(0, 10, 0))
	local Speaker = Instance.new("Part")
	Speaker.Name = "Speaker"
	Speaker.Anchored = true
	Speaker.CFrame = CFrame.new(0, 10, -5)
	Speaker.Parent = workspace
	local Tone = Instance.new("Sound")
	Tone.Name = "Tone"
	Tone.SoundId = "rbxassetid://9100000007"
	Tone.Looped = true
	Tone.RollOffMode = Enum.RollOffMode.Linear
	Tone.RollOffMinDistance = 4
	Tone.RollOffMaxDistance = 40
	Tone.Parent = Speaker
	local Post = Instance.new("Part")
	Post.Name = "Post"
	Post.Anchored = true
	Post.CFrame = CFrame.new(10, 10, 0) * CFrame.Angles(0, math.rad(90), 0)
	Post.Parent = workspace
	local Bell = Instance.new("Attachment")
	Bell.Name = "Bell"
	Bell.Position = Vector3.new(0, 0, -6) -- (4, 10, 0) in the world: the part is turned
	Bell.Parent = Post
	local Chime = Instance.new("Sound")
	Chime.Name = "Chime"
	Chime.SoundId = "rbxassetid://9100000006"
	Chime.Looped = true
	Chime.Parent = Bell
	local Flat = Instance.new("Sound")
	Flat.Name = "Flat"
	Flat.SoundId = "rbxassetid://9100000006"
	Flat.Parent = workspace
	Tone:Play()
	Chime:Play()
	Flat:Play()
	Frames(3)
	for Step = 1, 30 do
		Speaker.CFrame = CFrame.new(Step, 10, -5) -- a set each frame
		task.wait()
	end
	Frames(3) -- still: no rows
	Tone.RollOffMaxDistance = 20 -- a set
	Frames(2)
	Tone.Parent = workspace -- flat: a set with emitter null
	Frames(2)
	Tone.Parent = Speaker -- placed again
	SoundService:SetListener(Enum.ListenerType.ObjectCFrame, Post)
	Frames(2)
	workspace.CurrentCamera.CFrame = CFrame.new(0, 10, 10)
	SoundService:SetListener(Enum.ListenerType.Camera)
	Frames(2)
	Tone:Stop()
	Chime:Stop()
end
