const path = require("path");
const webpack = require("webpack");
const BundleTracker = require("webpack-bundle-tracker");
const MiniCssExtractPlugin = require("mini-css-extract-plugin");
const TerserPlugin = require("terser-webpack-plugin");
const CssMinimizerPlugin = require("css-minimizer-webpack-plugin");

module.exports = {
  context: __dirname,
  // Every page loads main first, so these bundles reuse the jQuery and select2 inside it
  // instead of carrying their own copy. Without main on the page they never start.
  entry: {
    main: "./assets/js/index",
    publicDisplay: { import: "./assets/js/publicDisplay", dependOn: "main" },
    registrationStyles: "./assets/css/registration.scss",
    registrationPortal: {
      import: "./assets/js/registration/index",
      dependOn: "main",
    },
    publicHome: "./assets/js/publicHome",
    bracket: { import: "./assets/js/bracket", dependOn: "main" },
    batchCheckin: { import: "./assets/js/batchCheckin", dependOn: "main" },
    tournamentTodo: "./assets/js/tournamentTodo",
    tournamentStart: "./assets/js/tournamentStart",
    emailManagement: "./assets/js/emailManagement",
  },
  optimization: {
    minimizer: [new TerserPlugin(), new CssMinimizerPlugin()],
  },
  output: {
    path: path.resolve(__dirname, "assets/webpack_bundles/"),
    publicPath: "/static/webpack_bundles/",
    filename: "[name]-[hash].js",
  },
  module: {
    rules: [
      {
        test: /\.css$/,
        use: [MiniCssExtractPlugin.loader, "css-loader"],
      },
      {
        test: /\.(png|jpe?g|gif)$/i,
        type: "asset/resource",
      },
      {
        test: /\.scss$/,
        use: [
          MiniCssExtractPlugin.loader,
          "css-loader",
          {
            loader: "sass-loader",
            options: {
              implementation: require("sass"),
            },
          },
        ],
      },
      {
        test: /\.js$/,
        exclude: /(node_modules)/,
        use: {
          loader: "babel-loader",
          options: {
            presets: ["@babel/preset-env"],
          },
        },
      },
    ],
  },
  resolve: {
    alias: {
      jquery: "jquery/src/jquery",
    },
    extensions: [".js", ".scss", ".css"],
  },

  plugins: [
    new BundleTracker({
      path: __dirname,
      filename: "webpack-stats.json",
    }),

    new MiniCssExtractPlugin({
      filename: "[name].css",
      chunkFilename: "[id].css",
    }),
    new webpack.ProvidePlugin({
      // inject ES5 modules as global vars
      $: "jquery",
      jQuery: "jquery",
      "window.jQuery": "jquery",
    }),
  ],
};
