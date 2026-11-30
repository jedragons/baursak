task("pwd-nest2", {
	run = function()
		sh([[echo "pwd-nest2"]])
		run("pwd-nest2-dep")
		sh([[pwd]])
	end,
})

task("pwd-nest2-dep", {
	run = function()
		sh([[echo "pwd-nest2-dep"]])
		sh([[pwd]])
	end,
	working_dir = "..",
})
