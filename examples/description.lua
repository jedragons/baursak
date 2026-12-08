-- Run `bk -f examples/description.lua --list` to see task descriptions.

--- Build the project
task("build", [[echo "Building..."]])

--- Run the test suite
---
--- Additional lines in a doc comment are ignored by `--list`.
task("test", function()
	print("Running tests...")
end)

task("deploy", {
	description = "Deploy the application to production",
	run = [[echo "Deploying..."]],
})

--- Internal note in doc comment (overridden by `description`)
task("release", {
	description = "Tag and publish a new release",
	run = [[echo "Releasing..."]],
})

-- Regular comments are not shown as task descriptions
task("clean", [[echo "Cleaning..."]])
