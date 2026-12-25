module \$block_ram #(
	parameter WIDTH = 16, LANE = 1,
	localparam ADDRESS = 12 - $clog2(WIDTH), STEP = 16 / WIDTH
) (
	input CLK_W,
	input [WIDTH/LANE-1:0] WE,
	input [ADDRESS-1:0] ADDR_W,
	input [WIDTH-1:0] WD,
	input CLK_R, EN_R,
	input [ADDRESS-1:0] ADDR_R,
	output [WIDTH-1:0] RD
);
	wire [15:0] RDATA, WDATA, MASK;
	genvar i;
	generate for (i = 0; i < WIDTH; i = i + 1) begin
		assign RD[i] = RDATA[i * STEP + (STEP - 1) / 2];
		assign WDATA[i * STEP + (STEP - 1) / 2] = WD[i];
		assign MASK[i] = !WE[i / LANE];
	end endgenerate
	SB_RAM40_4K #(
		.READ_MODE($clog2(STEP)),
		.WRITE_MODE($clog2(STEP))
	) _TECHMAP_REPLACE_ (
		.RCLK(CLK_R), .RCLKE(EN_R), .RE(1'b1), .RADDR(ADDR_R), .RDATA(RDATA),
		.WCLK(CLK_W), .WCLKE(|WE), .WE(1'b1), .WADDR(ADDR_W), .WDATA(WDATA), .MASK(MASK)
	);
endmodule
