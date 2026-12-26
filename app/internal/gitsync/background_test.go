package gitsync

import "testing"

func TestBackgroundState(t *testing.T) {
	for _, test := range []struct {
		output string
		want   BackgroundState
	}{
		{`{"running":true,"autostart":false,"installed":true}`, BackgroundState{Running: true}},
		{`{"running":false,"autostart":true}`, BackgroundState{Autostart: true}},
		{`{"running":false,"autostart":false}`, BackgroundState{}},
	} {
		got, err := parseBackground([]byte(test.output))
		if err != nil || got != test.want {
			t.Fatalf("parseBackground(%s) = %+v, %v", test.output, got, err)
		}
	}
}

func TestBackgroundRejectsInvalidStatus(t *testing.T) {
	for _, out := range []string{"", "{}", `{"running":false}`, `{"running":null,"autostart":true}`, `{"running":true,"autostart":"on"}`} {
		if _, err := parseBackground([]byte(out)); err == nil {
			t.Errorf("不应接受 %q", out)
		}
	}
}

func TestBackgroundMissingCLI(t *testing.T) {
	useCommonDirs(t)
	t.Setenv("PATH", t.TempDir())
	if _, err := Background(t.Context()); err == nil {
		t.Fatal("未安装 CLI 时应报告错误")
	}
}
