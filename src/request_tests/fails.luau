return function(Context)
	local RunService = game:GetService("RunService")
	local Store = game:GetService("DataStoreService"):GetDataStore("Saves")
	local Frames = 0
	RunService.Heartbeat:Connect(function()
		Frames += 1
	end)
	task.wait()
	local function Counted(Function, ...)
		local Before = Frames
		local Results = table.pack(pcall(Function, ...))
		Results.Frames = Frames - Before
		return Results
	end
	local Plain = Counted(Store.SetAsync, Store, "k", 5)
	print("plain", Plain.Frames, "frames")

	-- a request that takes half a second
	Context.OnRequest(function()
		task.wait(0.5)
	end)
	local Started = time()
	local Late = Counted(Store.GetAsync, Store, "k")
	local Took = time() - Started
	print("late", Late[1], Late[2], if Took > 0.5 and Took < 0.56 then "after 0.5 s and a frame" else Took)

	-- requests that fail
	Context.OnRequest(function(Request)
		if Request.Service == "DataStoreService" then
			return "502: API Services rejected request with error. HTTP 500"
		elseif Request.Service == "MemoryStoreService" then
			return "Code: InternalError, Error: down"
		elseif Request.Service == "TeleportService" then
			return "HTTP 403 (Forbidden)"
		end
		return "no"
	end)
	local Failed = Counted(Store.SetAsync, Store, "k", 6)
	print("failed", Failed[1], Failed[2], Failed.Frames, "frames")
	Context.OnRequest(nil)
	print("kept", (Store:GetAsync("k")))
	Context.OnRequest(function(Request)
		return if Request.Service == "MemoryStoreService" then "Code: InternalError, Error: down" elseif Request.Service == "TeleportService" then "HTTP 403 (Forbidden)" else "no"
	end)
	local Map = game:GetService("MemoryStoreService"):GetHashMap("Lobby")
	print("memory", pcall(Map.SetAsync, Map, "a", 1, 60))
	print("topic", pcall(function()
		game:GetService("MessagingService"):PublishAsync("Topic", "hello")
	end))
	print("reserve", pcall(function()
		return game:GetService("TeleportService"):ReserveServer(5)
	end))

	-- an update's read, transform and write stay one step, when its request arrives
	local Waits = { first = 0.4, last = 0 }
	Context.OnRequest(function(Request)
		task.wait(Waits[Request.Key] or 0)
	end)
	local Order = {}
	local Left = 2
	for _, Name in { "first", "last" } do
		task.spawn(function()
			Store:UpdateAsync(Name, function()
				table.insert(Order, Name)
				return Name
			end)
			Left -= 1
		end)
	end
	while Left > 0 do
		task.wait()
	end
	print("order late", table.concat(Order, ", "))

	-- the harness's own errors
	Context.OnRequest(function()
		error("the harness's own")
	end)
	local Raised, Value = pcall(Store.GetAsync, Store, "k")
	print("handler raised", Raised, Value)
	Context.OnRequest(function()
		return 5
	end)
	Raised, Value = pcall(Store.GetAsync, Store, "k")
	print("handler answered a number", Raised, Value)

	-- a cancelled caller's request never arrives
	Context.OnRequest(function()
		task.wait(1)
	end)
	local Thread = task.spawn(function()
		Store:SetAsync("kept out", true)
	end)
	task.wait(0.5)
	task.cancel(Thread)
	task.wait(1)
	Context.OnRequest(nil)
	print("cancelled", Store:GetAsync("kept out") ~= nil)

	-- a memory item written late lives its time from then
	Context.OnRequest(function(Request)
		task.wait(if Request.Method == "SetAsync" then 2 else 0)
	end)
	Map:SetAsync("late", true, 1)
	print("late item", Map:GetAsync("late"))
	task.wait(1.5)
	print("then", Map:GetAsync("late"))

	-- a teleport whose caller was cancelled is no longer under way
	local Ann = Context.Join({ identity = { name = "Ann" } })
	Context.OnRequest(function()
		task.wait(1)
	end)
	local Teleport = game:GetService("TeleportService")
	local First = task.spawn(function()
		Teleport:TeleportAsync(7, { Ann })
	end)
	print("under way", pcall(Teleport.TeleportAsync, Teleport, 7, { Ann }))
	task.cancel(First)
	print("cancelled teleport", pcall(Teleport.TeleportAsync, Teleport, 7, { Ann }))
	Context.OnRequest(nil)
	local Ok, Message = pcall(Context.OnRequest, 5)
	print("bad handler", Ok, (string.gsub(Message, "^[^:]*:%d+: ", "")))
	print("@done")
end
