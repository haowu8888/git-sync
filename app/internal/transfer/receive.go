package transfer

import "time"

// 按实际轮询时间计算近几秒的落盘速度。窗口失焦和重复刷新不能放大速度。
const receiveWindow = 5 * time.Second

type receiveSample struct {
	at    time.Time
	bytes uint64
}

func measureReceives(previous map[string][]receiveSample, records []TransferRecord, now time.Time) map[string][]receiveSample {
	next := make(map[string][]receiveSample)
	for _, rec := range records {
		// 断点清单会恢复旧进度，开始写入本次的文件后再建立采样基线。
		if rec.Direction != "receive" || rec.Status != "running" || rec.CurrentFile == "" {
			continue
		}
		samples := previous[rec.ID]
		if n := len(samples); n > 0 && rec.TransferredBytes < samples[n-1].bytes {
			samples = nil
		}
		for len(samples) > 0 && now.Sub(samples[0].at) > receiveWindow {
			samples = samples[1:]
		}
		point := receiveSample{at: now, bytes: rec.TransferredBytes}
		next[rec.ID] = append(samples[:len(samples):len(samples)], point)
	}
	return next
}

func receiveSpeed(samples []receiveSample) uint64 {
	if len(samples) < 2 {
		return 0
	}
	first, last := samples[0], samples[len(samples)-1]
	elapsed := last.at.Sub(first.at)
	if elapsed < time.Second {
		return 0
	}
	return uint64(float64(last.bytes-first.bytes) / elapsed.Seconds())
}
