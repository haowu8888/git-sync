module my-app

go 1.27.3

// node_modules 中有 npm 包自带的 Go 代码（如 flatted），排除出 ./... 等包模式
ignore ./node_modules

require github.com/egoist/mygo v0.7.4

require (
	github.com/ebitengine/purego v0.11.1 // indirect
	golang.org/x/net v0.59.0 // indirect
	golang.org/x/text v0.43.0 // indirect
)
