-- The recording behind events.json (src/record/sound_log_tests.rs): every kind of sound-log row, a loop, a playback and a loop
-- region, a seek, a SoundGroup and two voices on one path. Its tones are tests/data/sounds' two_44k_mono.ogg (2 s, as
-- rbxassetid://9100000007) and half_44k_mono.ogg (0.5 s, rbxassetid://9100000006), in the run's download cache. Its Sounds are
-- in a Folder, so they play flat and the rows carry no place (spatial/harness.luau places its voices).
return function(Context)
	local function Frames(Count)
		for _ = 1, Count do
			task.wait()
		end
	end
	local Speaker = Instance.new("Folder")
	Speaker.Name = "Speaker"
	Speaker.Parent = workspace
	local Group = Instance.new("SoundGroup")
	Group.Name = "Effects"
	Group.Volume = 0.5
	Group.Parent = game:GetService("SoundService")
	-- two Sounds of one name in one folder: one path, two voices
	local Long = Instance.new("Sound")
	Long.Name = "Tone"
	Long.SoundId = "rbxassetid://9100000007"
	Long.SoundGroup = Group
	Long.Parent = Speaker
	local Short = Instance.new("Sound")
	Short.Name = "Tone"
	Short.SoundId = "rbxassetid://9100000006"
	Short.Looped = true
	Short.Parent = Speaker
	Long:Play() -- heard at the call, its asset still loading: play
	Frames(6)
	Long.TimePosition = 1.5 -- a seek: set
	Frames(3)
	Long.Volume = 0.25 -- set
	Long:Pause() -- pause
	Frames(3)
	Long:Resume() -- resume, from where it held
	Short.PlaybackRegionsEnabled = true
	Short.PlaybackRegion = NumberRange.new(0.1, 0.4)
	Short.LoopRegion = NumberRange.new(0.2, 0.33)
	Short:Play() -- play from the region's start; it loops 0.2 to 0.33, which writes no rows
	Frames(60) -- Long reaches its natural end: end
	Short.PlaybackSpeed = 2 -- set
	Frames(3)
	Short:Stop() -- stop
	game:GetService("SoundService"):PlayLocalSound(Long) -- a local play: a voice of its own, one row, from the TimePosition read (0)
	Long:Play() -- a new playback after the end: a fresh voice, from the TimePosition last written
	Frames(2)
	Long:Stop()
end
