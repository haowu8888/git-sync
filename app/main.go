// Command my-app 是应用入口：启动逻辑见 internal/app。
package main

import (
	"log"

	"my-app/internal/app"
)

func main() {
	if err := app.Run(); err != nil {
		log.Fatal(err)
	}
}
