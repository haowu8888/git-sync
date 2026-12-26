package transfer

// TransferConfig 是文件接收的配置。
type TransferConfig struct {
	ReceiveDir string `json:"receiveDir"`
	Enabled    bool   `json:"enabled"`
}

// TransferItem 是顶层发送/接收项的摘要。
type TransferItem struct {
	Name  string `json:"name"`
	IsDir bool   `json:"isDir"`
	Size  uint64 `json:"size"`
}

// TransferRecord 是一条传输记录（发送或接收）。
type TransferRecord struct {
	ID               string         `json:"id"`
	Direction        string         `json:"direction"`
	Peer             string         `json:"peer"`
	Status           string         `json:"status"`
	Stage            string         `json:"stage,omitempty"`
	Title            string         `json:"title"`
	Items            []TransferItem `json:"items"`
	SourcePaths      []string       `json:"sourcePaths"`
	SaveDir          string         `json:"saveDir,omitempty"`
	SavedPaths       []string       `json:"savedPaths"`
	TotalFiles       uint64         `json:"totalFiles"`
	CompletedFiles   uint64         `json:"completedFiles"`
	TotalBytes       uint64         `json:"totalBytes"`
	TransferredBytes uint64         `json:"transferredBytes"`
	CurrentFile      string         `json:"currentFile,omitempty"`
	SpeedBps         uint64         `json:"speedBps,omitempty"`
	CreatedAt        uint64         `json:"createdAt"`
	UpdatedAt        uint64         `json:"updatedAt"`
	Error            string         `json:"error,omitempty"`
}

// TransferState 是前端展示所需的完整传输状态。
type TransferState struct {
	// Supported 为 false 表示未安装 gitsync 或版本不支持 transfer 子命令。
	Supported bool             `json:"supported"`
	Config    TransferConfig   `json:"config"`
	Transfers []TransferRecord `json:"transfers"`
	Error     string           `json:"error,omitempty"`
}

// ---- CLI JSON 结构（snake_case） ----

type cliConfig struct {
	ReceiveDir string `json:"receive_dir"`
	Enabled    bool   `json:"enabled"`
}

type cliItem struct {
	Name  string `json:"name"`
	IsDir bool   `json:"is_dir"`
	Size  uint64 `json:"size"`
}

type cliRecord struct {
	ID               string    `json:"id"`
	Direction        string    `json:"direction"`
	Peer             string    `json:"peer"`
	Status           string    `json:"status"`
	Title            string    `json:"title"`
	Items            []cliItem `json:"items"`
	SourcePaths      []string  `json:"source_paths"`
	SaveDir          string    `json:"save_dir"`
	SavedPaths       []string  `json:"saved_paths"`
	TotalFiles       uint64    `json:"total_files"`
	CompletedFiles   uint64    `json:"completed_files"`
	TotalBytes       uint64    `json:"total_bytes"`
	TransferredBytes uint64    `json:"transferred_bytes"`
	CurrentFile      string    `json:"current_file"`
	CreatedAt        uint64    `json:"created_at"`
	UpdatedAt        uint64    `json:"updated_at"`
	Error            string    `json:"error"`
}

func (r cliRecord) toRecord() TransferRecord {
	items := make([]TransferItem, 0, len(r.Items))
	for _, it := range r.Items {
		items = append(items, TransferItem(it))
	}
	src := r.SourcePaths
	if src == nil {
		src = []string{}
	}
	saved := r.SavedPaths
	if saved == nil {
		saved = []string{}
	}
	return TransferRecord{
		ID:               r.ID,
		Direction:        r.Direction,
		Peer:             r.Peer,
		Status:           r.Status,
		Title:            r.Title,
		Items:            items,
		SourcePaths:      src,
		SaveDir:          r.SaveDir,
		SavedPaths:       saved,
		TotalFiles:       r.TotalFiles,
		CompletedFiles:   r.CompletedFiles,
		TotalBytes:       r.TotalBytes,
		TransferredBytes: r.TransferredBytes,
		CurrentFile:      r.CurrentFile,
		CreatedAt:        r.CreatedAt,
		UpdatedAt:        r.UpdatedAt,
		Error:            r.Error,
	}
}

type cliTransferList struct {
	Config    cliConfig   `json:"config"`
	Transfers []cliRecord `json:"transfers"`
}

type cliEvent struct {
	Stage            string     `json:"stage"`
	Event            string     `json:"event"`
	ID               string     `json:"id"`
	Transfer         *cliRecord `json:"transfer"`
	TransferredBytes uint64     `json:"transferred_bytes"`
	TotalBytes       uint64     `json:"total_bytes"`
	CompletedFiles   uint64     `json:"completed_files"`
	TotalFiles       uint64     `json:"total_files"`
	CurrentFile      string     `json:"current_file"`
	SpeedBps         uint64     `json:"speed_bps"`
	Error            string     `json:"error"`
}
