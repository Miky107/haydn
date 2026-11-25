package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io"
	"os"
	"path"
	"runtime"

	"github.com/fzipp/gocyclo"
	"github.com/uudashr/gocognit"
)

const (
	version          = 1
	maxRequestBytes  = 1024 * 1024
	maxResponseBytes = 4 * 1024 * 1024
	maxSourceBytes   = 64 * 1024
)

type request struct {
	SchemaVersion int         `json:"schema_version"`
	Baseline      string      `json:"baseline"`
	Candidate     string      `json:"candidate"`
	Files         []fileInput `json:"files"`
}

type fileInput struct {
	Path    string  `json:"path"`
	Dialect string  `json:"dialect"`
	Before  *string `json:"before"`
	After   *string `json:"after"`
}

type response struct {
	SchemaVersion   int          `json:"schema_version"`
	Baseline        string       `json:"baseline"`
	Candidate       string       `json:"candidate"`
	Provider        string       `json:"provider"`
	ProviderVersion string       `json:"provider_version"`
	Method          string       `json:"method"`
	Parser          string       `json:"parser"`
	Files           []fileOutput `json:"files"`
}

type fileOutput struct {
	Path    string       `json:"path"`
	Dialect string       `json:"dialect"`
	Grammar string       `json:"grammar"`
	Before  *observation `json:"before"`
	After   *observation `json:"after"`
}

type observation struct {
	Status string  `json:"status"`
	Units  *[]unit `json:"units,omitempty"`
}

type unit struct {
	Name          string         `json:"name"`
	StartLine     int            `json:"start_line"`
	EndLine       int            `json:"end_line"`
	Span          span           `json:"span"`
	Scores        scores         `json:"scores"`
	Contributions []contribution `json:"contributions,omitempty"`
}

type span struct {
	StartByte int `json:"start_byte"`
	EndByte   int `json:"end_byte"`
	StartLine int `json:"start_line"`
	EndLine   int `json:"end_line"`
}

type scores struct {
	Cyclomatic int `json:"cyclomatic"`
	Cognitive  int `json:"cognitive"`
}

type contribution struct {
	Construct string `json:"construct"`
	Increment int    `json:"increment"`
	Nesting   int    `json:"nesting"`
	Byte      int    `json:"byte"`
	Line      int    `json:"line"`
}

func main() {
	if err := run(os.Stdin, os.Stdout); err != nil {
		fmt.Fprintln(os.Stderr, "haydn-go-complexity:", err)
		os.Exit(1)
	}
}

func run(in io.Reader, out io.Writer) error {
	data, err := io.ReadAll(io.LimitReader(in, maxRequestBytes+1))
	if err != nil {
		return err
	}
	if len(data) > maxRequestBytes {
		return errors.New("complexity request exceeded the input limit")
	}
	var query request
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&query); err != nil {
		return err
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return errors.New("expected one complexity request")
	}
	if query.SchemaVersion != version {
		return errors.New("unsupported complexity request version")
	}

	report := response{
		SchemaVersion:   version,
		Baseline:        query.Baseline,
		Candidate:       query.Candidate,
		Provider:        "gocyclo+gocognit",
		ProviderVersion: "gocyclo 0.6.0; gocognit 1.3.0",
		Method:          "go-function-recursion-in-file-v1",
		Parser:          "go/parser " + runtime.Version(),
		Files:           make([]fileOutput, 0, len(query.Files)),
	}
	for _, file := range query.Files {
		if file.Dialect != "go" || path.Ext(file.Path) != ".go" {
			return errors.New("path does not match the requested Go metric dialect")
		}
		if oversized(file.Before) || oversized(file.After) {
			return errors.New("metric source exceeded the size limit")
		}
		report.Files = append(report.Files, fileOutput{
			Path: file.Path, Dialect: file.Dialect, Grammar: report.Parser,
			Before: measure(file.Path, file.Before),
			After:  measure(file.Path, file.After),
		})
	}
	encoded, err := json.Marshal(report)
	if err != nil {
		return err
	}
	if len(encoded) > maxResponseBytes {
		return errors.New("complexity response exceeded the output limit")
	}
	_, err = out.Write(encoded)
	return err
}

func oversized(source *string) bool {
	return source != nil && len(*source) > maxSourceBytes
}

func measure(filename string, source *string) *observation {
	if source == nil {
		return nil
	}
	positions := token.NewFileSet()
	file, err := parser.ParseFile(positions, filename, *source, parser.ParseComments)
	if err != nil {
		return &observation{Status: "syntax_error"}
	}
	recursive := gocognit.RecursiveFuncs([]*ast.File{file}, nil)
	units := make([]unit, 0)
	for _, declaration := range file.Decls {
		function, ok := declaration.(*ast.FuncDecl)
		if ok && function.Body != nil {
			units = append(units, measureFunction(positions, function, recursive[function]))
		}
	}
	return &observation{Status: "measured", Units: &units}
}

func measureFunction(positions *token.FileSet, function *ast.FuncDecl, recursive bool) unit {
	start := positions.PositionFor(function.Pos(), false)
	end := positions.PositionFor(function.End(), false)
	cognitive := gocognit.ScanComplexityWithRecursion(function, recursive, true)
	unit := unit{
		Name: function.Name.Name, StartLine: start.Line, EndLine: end.Line,
		Span:   span{start.Offset, end.Offset, start.Line, end.Line},
		Scores: scores{Cyclomatic: gocyclo.Complexity(function), Cognitive: cognitive.Complexity},
	}
	for _, diagnostic := range cognitive.Diagnostics {
		position := positions.PositionFor(diagnostic.Pos, false)
		unit.Contributions = append(unit.Contributions, contribution{
			Construct: diagnostic.Text, Increment: diagnostic.Inc, Nesting: diagnostic.Nesting,
			Byte: position.Offset, Line: position.Line,
		})
	}
	return unit
}
