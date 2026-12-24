// Gin + GORM + html/template: the seven matched workloads.
//
// Gin ships no ORM and no view layer of its own beyond Go's html/template, so
// GORM is added, as Sequelize is for Express and Jennifer for Kemal.
package main

import (
	"embed"
	"html/template"
	"log"
	"math/rand/v2"
	"net/http"
	"os"
	"strconv"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/postgres"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

// Post is also the shape of the JSON rows: {id, title, views}, in that order.
type Post struct {
	ID    int64  `json:"id"`
	Title string `json:"title"`
	Views int64  `json:"views"`
}

// Wpost maps to `wposts`, the write table.
type Wpost struct {
	ID    int64
	Title string
	Views int64
}

type page struct {
	Title string
	Items []Post
}

//go:embed views/*.html
var views embed.FS

func env(name, fallback string) string {
	if v := os.Getenv(name); v != "" {
		return v
	}
	return fallback
}

// rows builds the 50 in-memory rows every stack serves.
func rows() []Post {
	out := make([]Post, 0, 50)
	for i := int64(1); i <= 50; i++ {
		out = append(out, Post{ID: i, Title: "Post title " + strconv.FormatInt(i, 10), Views: i * 7})
	}
	return out
}

func connect() (*gorm.DB, error) {
	db, err := gorm.Open(postgres.Open(env("PGURL", "postgres://bench:bench@127.0.0.1:5433/bench")), &gorm.Config{
		Logger: logger.Default.LogMode(logger.Error),
		// GORM wraps each write in BEGIN/COMMIT unless told not to. Every write
		// here is one statement, which Express, Laravel and Django send alone too.
		// GORM_TX=1 measures GORM's default.
		SkipDefaultTransaction: os.Getenv("GORM_TX") != "1",
	})
	if err != nil {
		return nil, err
	}
	pool, err := db.DB()
	if err != nil {
		return nil, err
	}
	// One process, so one pool of the 80 connections every stack gets (16 x 5).
	pool.SetMaxOpenConns(80)
	pool.SetMaxIdleConns(80)
	return db, pool.Ping()
}

func main() {
	db, err := connect()
	if err != nil {
		log.Fatal(err)
	}
	// WPOOL (default 800,000) is the size of the write table, read once at boot.
	wpool, err := strconv.ParseInt(env("WPOOL", "800000"), 10, 64)
	if err != nil {
		log.Fatal(err)
	}
	wkey := func() int64 { return rand.Int64N(wpool) + 1 }

	gin.SetMode(gin.ReleaseMode)
	r := gin.New() // no request log, as for every stack
	r.Use(gin.Recovery())
	r.SetHTMLTemplate(template.Must(template.ParseFS(views, "views/*.html")))

	fail := func(c *gin.Context, err error) { c.String(http.StatusInternalServerError, err.Error()) }
	// The three columns, projected in the database.
	dbRows := func(c *gin.Context) ([]Post, error) {
		var posts []Post
		err := db.WithContext(c.Request.Context()).Select("id", "title", "views").Find(&posts).Error
		return posts, err
	}

	r.GET("/json", func(c *gin.Context) { c.JSON(http.StatusOK, rows()) })
	r.GET("/template", func(c *gin.Context) {
		c.HTML(http.StatusOK, "layout.html", page{Title: "Posts", Items: rows()})
	})
	r.GET("/db", func(c *gin.Context) {
		posts, err := dbRows(c)
		if err != nil {
			fail(c, err)
			return
		}
		c.JSON(http.StatusOK, posts)
	})
	r.GET("/db-template", func(c *gin.Context) {
		posts, err := dbRows(c)
		if err != nil {
			fail(c, err)
			return
		}
		c.HTML(http.StatusOK, "layout.html", page{Title: "Posts", Items: posts})
	})

	// Writes: one operation per request, on a random key of the write table.
	r.POST("/w", func(c *gin.Context) {
		if err := db.WithContext(c.Request.Context()).Create(&Wpost{Title: "Post title 0", Views: 7}).Error; err != nil {
			fail(c, err)
			return
		}
		c.Status(http.StatusCreated)
	})
	r.PATCH("/w", func(c *gin.Context) {
		err := db.WithContext(c.Request.Context()).Model(&Wpost{}).Where("id = ?", wkey()).Update("views", 42).Error
		if err != nil {
			fail(c, err)
			return
		}
		c.Status(http.StatusOK)
	})
	r.DELETE("/w", func(c *gin.Context) {
		if err := db.WithContext(c.Request.Context()).Where("id = ?", wkey()).Delete(&Wpost{}).Error; err != nil {
			fail(c, err)
			return
		}
		c.Status(http.StatusOK)
	})

	log.Fatal(r.Run("127.0.0.1:" + env("PORT", "5110")))
}
